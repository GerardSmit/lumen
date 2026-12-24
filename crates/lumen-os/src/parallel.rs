//! Work shared by the cores.
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// The most threads that share a piece of work: more gain little and take the machine from others.
const MOST: usize = 8;

/// Call `f` with every item, and give what it returns in their order. Other threads help when the
/// `weight` of all items together is at least `worth`, as many as finish with the heaviest item, which
/// goes first. A target without threads does the same on the one it has.
pub fn each<T: Send, R: Send>(
    items: impl IntoIterator<Item = T>, worth: usize, weight: impl Fn(&T) -> usize, f: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let mut items: Vec<(usize, usize, T)> = items.into_iter().enumerate().map(|(at, item)| (weight(&item), at, item)).collect();
    let all: usize = items.iter().map(|i| i.0).sum();
    let heaviest = items.iter().map(|i| i.0).max().unwrap_or(0).max(1);
    let threads = match all.div_ceil(heaviest).min(items.len()) {
        n if n > 1 && all >= worth => crate::sched::current().available_parallelism().get().min(MOST).min(n),
        _ => 1,
    };
    if threads == 1 { return items.into_iter().map(|(_, _, item)| f(item)).collect(); }
    items.sort_by_key(|i| std::cmp::Reverse(i.0));
    let mut out: Vec<Option<R>> = items.iter().map(|_| None).collect();
    let left = Mutex::new(items.into_iter());
    let work = || {
        let mut done = Vec::new();
        loop {
            let next = left.lock().unwrap_or_else(|e| e.into_inner()).next();
            let Some((_, at, item)) = next else { return done };
            done.push((at, f(item)));
        }
    };
    std::thread::scope(|scope| {
        // A thread that cannot start leaves its share to the others.
        let helpers: Vec<_> = (1..threads)
            .filter_map(|_| std::thread::Builder::new().stack_size(STACK).spawn_scoped(scope, work).ok())
            .collect();
        for (at, r) in work() { out[at] = Some(r); }
        for helper in helpers {
            match helper.join() {
                Ok(done) => for (at, r) in done { out[at] = Some(r); },
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
    });
    out.into_iter().flatten().collect()
}

const STACK: usize = 8 << 20;

/// How often [`Ahead::take`] looks again before it sleeps.
const SPINS: usize = 200;

/// How long a thread of an [`Ahead`] waits for more to do.
const PATIENCE: Duration = Duration::from_millis(50);

/// Pieces of work that other threads start on before anything needs the results.
///
/// A piece that no thread got to yet is done by the one that takes it, so a target without threads
/// does each when it is needed.
pub struct Ahead<T, R>(Arc<Shared<T, R>>);

struct Shared<T, R> {
    run: fn(T) -> R,
    stack: usize,
    state: Mutex<State<T, R>>,
    added: Condvar,
    finished: Condvar,
}

struct State<T, R> {
    pieces: Vec<Piece<T, R>>,
    /// Every piece before this one was begun.
    next: usize,
    threads: usize,
    idle: usize,
    /// The threads that are doing a piece.
    busy: usize,
    closed: bool,
}

enum Piece<T, R> {
    Left(T),
    /// For whoever takes it.
    Kept(T),
    Begun,
    Done(R),
    /// Someone took it, or doing it panicked.
    Gone,
}

impl<T, R> Shared<T, R> {
    fn state(&self) -> MutexGuard<'_, State<T, R>> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }

    fn help(&self) {
        let mut state = self.state();
        while !state.closed {
            let Some(at) = (state.next..state.pieces.len()).find(|&at| matches!(state.pieces[at], Piece::Left(_))) else {
                state.next = state.pieces.len();
                state.idle += 1;
                let (woken, wait) = self.added.wait_timeout(state, PATIENCE).unwrap_or_else(|e| e.into_inner());
                state = woken;
                state.idle -= 1;
                if wait.timed_out() && state.next == state.pieces.len() { break; }
                continue;
            };
            state.next = at + 1;
            state.busy += 1;
            let Piece::Left(item) = std::mem::replace(&mut state.pieces[at], Piece::Begun) else { unreachable!("the piece is left") };
            drop(state);
            let mut end = End { shared: self, at, result: None };
            end.result = Some((self.run)(item));
            drop(end);
            state = self.state();
        }
        state.threads -= 1;
    }
}

/// Publishes the result of a piece, or that there will be none.
struct End<'a, T, R> {
    shared: &'a Shared<T, R>,
    at: usize,
    result: Option<R>,
}

impl<T, R> Drop for End<'_, T, R> {
    fn drop(&mut self) {
        let mut state = self.shared.state();
        let result = self.result.take().map_or(Piece::Gone, Piece::Done);
        if let Some(piece) = state.pieces.get_mut(self.at) { *piece = result; }
        state.busy -= 1;
        drop(state);
        self.shared.finished.notify_all();
    }
}

impl<T: Send + 'static, R: Send + 'static> Ahead<T, R> {
    pub fn new(run: fn(T) -> R) -> Self { Self::with_stack(STACK, run) }

    /// Its threads have `stack` bytes of stack.
    pub fn with_stack(stack: usize, run: fn(T) -> R) -> Self {
        let state = State { pieces: Vec::new(), next: 0, threads: 0, idle: 0, busy: 0, closed: false };
        Self(Arc::new(Shared { run, stack, state: Mutex::new(state), added: Condvar::new(), finished: Condvar::new() }))
    }

    /// Whether any thread helps.
    pub fn helps() -> bool { helpers() > 0 }

    /// The number of the new piece.
    pub fn add(&self, item: T) -> usize {
        let mut state = self.0.state();
        state.pieces.push(Piece::Left(item));
        let at = state.pieces.len() - 1;
        if state.closed { return at; }
        let start = state.idle == 0 && state.threads < helpers();
        state.threads += usize::from(start);
        drop(state);
        if !start {
            self.0.added.notify_one();
            return at;
        }
        let shared = self.0.clone();
        if std::thread::Builder::new().stack_size(self.0.stack).spawn(move || shared.help()).is_err() { self.0.state().threads -= 1; }
        at
    }

    /// Like [`Ahead::add`] for a piece that no other thread starts on.
    pub fn keep(&self, item: T) -> usize {
        let mut state = self.0.state();
        state.pieces.push(Piece::Kept(item));
        state.pieces.len() - 1
    }

    /// Forget the pieces, once no other thread is doing one.
    pub fn end(&self) {
        let mut state = self.0.state();
        state.closed = true;
        while state.busy > 0 { state = self.0.finished.wait(state).unwrap_or_else(|e| e.into_inner()); }
        let left = std::mem::take(&mut state.pieces);
        drop(state);
        self.0.added.notify_all();
        drop(left);
    }

    /// The result of piece `at`. None for one that was taken before or that panicked.
    pub fn take(&self, at: usize) -> Option<R> {
        let mut state = self.0.state();
        // Most pieces are done sooner than a thread that sleeps is awake again.
        for _ in 0..SPINS {
            if !matches!(state.pieces.get(at), Some(Piece::Begun)) { break; }
            drop(state);
            for _ in 0..64 { std::hint::spin_loop(); }
            state = self.0.state();
        }
        loop {
            match std::mem::replace(state.pieces.get_mut(at)?, Piece::Gone) {
                Piece::Left(item) | Piece::Kept(item) => {
                    drop(state);
                    return Some((self.0.run)(item));
                }
                Piece::Begun => {
                    state.pieces[at] = Piece::Begun;
                    state = self.0.finished.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                Piece::Done(result) => return Some(result),
                Piece::Gone => return None,
            }
        }
    }
}

impl<T, R> Drop for Ahead<T, R> {
    fn drop(&mut self) {
        self.0.state().closed = true;
        self.0.added.notify_all();
    }
}

fn helpers() -> usize { crate::sched::current().available_parallelism().get().min(MOST) - 1 }

#[cfg(test)]
mod tests {
    use super::Ahead;

    #[test]
    fn pieces_are_taken_once_in_any_order() {
        let ahead = Ahead::new(|n: usize| n * 2);
        let places: Vec<usize> = (0..500).map(|n| ahead.add(n)).collect();
        for &at in places.iter().rev() { assert_eq!(ahead.take(at), Some(at * 2)); }
        assert_eq!(ahead.take(places[3]), None);
        assert_eq!(ahead.take(500), None);
        assert_eq!(ahead.take(ahead.add(21)), Some(42));
    }

    #[test]
    fn a_piece_that_panics_has_no_result() {
        let ahead = Ahead::new(|n: usize| if n == 1 { panic!("one") } else { n });
        let at = ahead.add(1);
        let next = ahead.add(2);
        while Ahead::<usize, usize>::helps() && !matches!(ahead.0.state().pieces[at], super::Piece::Gone) { std::thread::yield_now(); }
        assert_eq!(ahead.take(next), Some(2));
    }

    #[test]
    fn results_keep_the_order_of_the_items() {
        for worth in [0, usize::MAX] {
            let out = super::each(0..1000usize, worth, |&n| n % 7, |n| n * 2);
            assert!(out.iter().enumerate().all(|(k, &r)| r == 2 * k) && out.len() == 1000);
        }
    }
}
