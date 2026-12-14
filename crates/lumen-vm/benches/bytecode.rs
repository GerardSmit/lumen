//! The shared dispatch loop on a toy language: recursive calls, a numeric loop and closure
//! calls. Compare with the same programs in JS (`docs/lumen-vm.md`, `bytecode`).
//!
//! Run with `cargo bench -p lumen-vm --bench bytecode` (or `--profile fast`).

#[path = "../../lumen-js/benches/support/harness.rs"]
mod harness;
#[path = "../tests/support/toy.rs"]
mod toy;

use harness::{black_box, Bench};
use lumen_vm::bytecode::{call, Thread};
use toy::{closure_loop, fib_closure, num, sum_loop, Toy};

fn main() {
    let mut toy = Toy::default();
    let mut th = Thread::<Toy>::new();
    let mut bench = Bench::new();
    let mut run = |toy: &mut Toy, f: &toy::Value, n: f64| {
        let r = call(toy, &mut th, f.clone(), &[num(n)]).unwrap();
        let v = th.rets(r)[0].num();
        th.pop_rets(r);
        v
    };

    let fib = fib_closure(&mut toy);
    assert_eq!(run(&mut toy, &fib, 20.0), 6765.0);
    bench.run("fib(30)", || {
        black_box(run(&mut toy, &fib, 30.0));
    });

    let sum = sum_loop();
    assert_eq!(run(&mut toy, &sum, 100.0), 5050.0);
    bench.run("numeric loop 10M", || {
        black_box(run(&mut toy, &sum, 1e7));
    });

    let cl = closure_loop();
    assert_eq!(run(&mut toy, &cl, 10.0), 10.0);
    bench.run("closure calls 1M", || {
        black_box(run(&mut toy, &cl, 1e6));
    });
    bench.report();
}
