//! Generators that are closed before they end, on every engine tier.

#[path = "support/tiers.rs"]
mod tiers;

/// What all programs start with.
const SHARED: &str = r#"const drive = (g, sends) => {
  const out = [], put = r => out.push(JSON.stringify(r.value) + (r.done ? '.' : ''));
  for (const [how, v] of sends) {
    try { put(g[how](v)); } catch (e) { out.push('!' + (e instanceof Error ? e.name : e)); }
  }
  return out.join(' ');
};
const close = [['next'], ['return', 'R'], ['next'], ['next'], ['return', 'S']];
const all = (sends, ...gs) => gs.map(g => { let r; for (let i = 0; i < 300; i++) { log.length = 0; r = drive(g(), sends) + ' | ' + log.join(); } return r; }).join('\n');
const log = [];
"#;

fn check(program: &str, expected: &str) {
    tiers::check(&[SHARED, program].concat(), expected);
}

/// What a `finally` throws while a generator is closed is caught by the handlers around it.
#[test]
fn handlers_after_a_block_that_runs_last() {
    check(
        "all(close,
           function* () { try { try { yield 1; } finally { throw 'x'; } } catch (e) { log.push(e); } log.push('after'); },
           function* () { try { try { yield 1; } finally { throw 'x'; } } catch (e) { log.push(e); yield 2; } finally { log.push('last'); } yield 3; },
           function* () { try { try { yield 1; } catch (e) { log.push('never'); } finally { throw 'x'; } } catch (e) { log.push(e); } },
           function* () { try { yield 1; } catch (e) { log.push('never'); } log.push('never'); },
           function* () { try { yield 1; } catch (e) { log.push('never'); } finally { log.push('last'); } log.push('never'); },
           function* () { try { try { yield 1; } finally { log.push('a'); } } catch (e) { log.push('never'); } finally { log.push('b'); } },
           function* () { try { try { yield 1; } finally { try { throw 1; } catch (e) { log.push(e); } } } catch (e) { log.push('never'); } finally { log.push('b'); } },
           function* () { for (const x of [1, 2]) { try { yield x; } finally { continue; } } log.push('end'); },
           function* () { for (const x of [1, 2]) { try { yield x; } finally { break; } } log.push('end'); yield 9; },
           function* () { l: try { yield 1; } finally { break l; } yield 2; },
           function* () { try { yield 1; } finally { return 'own'; } },
           function* () { try { yield 1; } finally { yield 2; log.push('on'); } },
           function* () { try { yield 1; } finally { yield 2; return 'own'; } },
           function* () { try { try { yield 1; } finally { yield 2; } } finally { yield 3; } },
           function* () { try { try { yield 1; } finally { yield 2; throw 'x'; } } catch (e) { yield e; } return 4; },
         )",
        "1 undefined. undefined. undefined. \"S\". | x,after\n1 2 3 undefined. \"S\". | x,last\n1 undefined. undefined. undefined. \"S\". | x\n1 \"R\". undefined. undefined. \"S\". | \n1 \"R\". undefined. undefined. \"S\". | last\n1 \"R\". undefined. undefined. \"S\". | a,b\n1 \"R\". undefined. undefined. \"S\". | 1,b\n1 2 undefined. undefined. \"S\". | end\n1 9 undefined. undefined. \"S\". | end\n1 2 undefined. undefined. \"S\". | \n1 \"own\". undefined. undefined. \"S\". | \n1 2 \"R\". undefined. \"S\". | on\n1 2 \"own\". undefined. \"S\". | \n1 2 3 \"R\". \"S\". | \n1 2 \"x\" 4. \"S\". | ",
    );
}

/// Closing a generator closes the iterators it goes over, and what that throws can be caught.
#[test]
fn iterators_of_a_generator_that_is_closed() {
    check(
        "const items = (name, fails) => ({ i: 0, [Symbol.iterator]() { return this; }, next() { return { value: this.i++, done: this.i > 4 }; }, return() { log.push(name); if (fails) throw name + '!'; return {}; } });
         all(close,
           function* () { for (const x of items('a')) yield x; },
           function* () { for (const x of items('a')) for (const y of items('b')) yield y; },
           function* () { try { for (const x of items('a', true)) yield x; } catch (e) { log.push(e); } yield 5; },
           function* () { try { for (const x of items('a', true)) try { yield x; } catch (e) { log.push('never'); } } catch (e) { log.push(e); } yield 5; },
           function* () { try { for (const x of items('a')) for (const y of items('b', true)) yield y; } catch (e) { log.push(e); } },
           function* () { const [a] = items('a'); yield a; },
           function* () { const [a, b = yield 1] = items('a'); yield a; },
         )",
        "0 \"R\". undefined. undefined. \"S\". | a\n0 \"R\". undefined. undefined. \"S\". | b,a\n0 5 undefined. undefined. \"S\". | a,a!\n0 5 undefined. undefined. \"S\". | a,a!\n0 undefined. undefined. undefined. \"S\". | b,a,b!\n0 \"R\". undefined. undefined. \"S\". | a\n0 \"R\". undefined. undefined. \"S\". | a",
    );
}

/// `yield*` hands the end on, and goes on where the inner one throws or yields instead.
#[test]
fn generators_in_generators() {
    check(
        r#"const inner = [
           function* () { try { yield 1; } finally { log.push('in'); } },
           function* () { try { yield 1; } finally { throw 'x'; } },
           function* () { try { yield 1; } finally { yield 2; } },
           function* () { try { yield 1; } finally { return 'own'; } },
         ];
         all(close, ...inner.map(g => function* () { try { log.push(yield* g()); } catch (e) { log.push('caught ' + e); } finally { log.push('last'); } yield 7; }))
           + '\n' + all(close, ...inner.map(g => function* () { try { try { yield* g(); } finally { throw 'y'; } } catch (e) { yield e; } }))"#,
        "1 \"R\". undefined. undefined. \"S\". | in,last\n1 7 undefined. undefined. \"S\". | caught x,last\n1 2 7 undefined. \"S\". | R,last\n1 \"own\". undefined. undefined. \"S\". | last\n1 \"y\" undefined. undefined. \"S\". | in\n1 \"y\" undefined. undefined. \"S\". | \n1 2 \"y\" undefined. \"S\". | \n1 \"y\" undefined. undefined. \"S\". | ",
    );
}

/// The handlers of a generator are the same whether it was closed before or not.
#[test]
fn errors_sent_and_returns_after_them() {
    check(
        "all([['next'], ['throw', 't'], ['return', 'R'], ['next']],
           function* () { try { yield 1; } catch (e) { log.push(e); yield 2; } finally { log.push('last'); } },
           function* () { try { try { yield 1; } catch (e) { log.push(e); yield 2; } finally { throw 'z'; } } catch (e) { yield e; } },
           function* () { for (;;) try { yield 1; } catch (e) { log.push(e); } },
           function* () { for (let i = 0; ; i++) try { yield i; } catch (e) { log.push(e); } finally { if (i < 3) continue; } },
         )",
        "1 2 \"R\". undefined. | t,last\n1 2 \"z\" undefined. | t\n1 1 \"R\". undefined. | t\n0 1 2 3 | t",
    );
}

/// A loop over a generator that ends early closes it, and what the generator then does stays its own.
#[test]
fn loops_that_stop_early() {
    check(
        "const g = function* (n) { for (let i = 0; i < n; i++) { try { try { yield i; } finally { log.push('f' + i); if (i % 2) throw 'odd'; } } catch (e) { log.push(e); } } };
         const f = n => { let sum = 0; for (const x of g(9)) { sum += x; if (x === n) break; } return sum; };
         let r = ''; for (let i = 0; i < 400; i++) { log.length = 0; r = f(i % 5) + ' ' + log.join(); } r",
        "10 f0,f1,odd,f2,f3,odd,f4",
    );
}
