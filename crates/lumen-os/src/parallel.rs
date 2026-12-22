//! One piece of work shared by the cores.
use std::sync::Mutex;

/// The most threads that share a piece of work: more gain little and take the machine from others.
const MOST: usize = 8;

/// Call `f` with every item, and give what it returns in their order. Other threads help when the
/// `weight` of all items together is at least `worth`; the heaviest items go first. A target without
/// threads does the same on the one it has.
pub fn each<T: Send, R: Send>(
    items: impl IntoIterator<Item = T>, worth: usize, weight: impl Fn(&T) -> usize, f: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let mut items: Vec<(usize, usize, T)> = items.into_iter().enumerate().map(|(at, item)| (weight(&item), at, item)).collect();
    let all: usize = items.iter().map(|i| i.0).sum();
    let threads = match items.len() {
        0 | 1 => 1,
        n if all >= worth => crate::sched::current().available_parallelism().get().min(MOST).min(n),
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

#[cfg(test)]
mod tests {
    #[test]
    fn results_keep_the_order_of_the_items() {
        for worth in [0, usize::MAX] {
            let out = super::each(0..1000usize, worth, |&n| n % 7, |n| n * 2);
            assert!(out.iter().enumerate().all(|(k, &r)| r == 2 * k) && out.len() == 1000);
        }
    }
}
