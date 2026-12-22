// yield* hands every request to the iterator behind it, and closing a generator runs its finally blocks.
const show = (...all) => console.log(all.map((v) => typeof v === 'object' ? JSON.stringify(v) : v).join(' '));
const failure = (e) => e instanceof TypeError ? 'TypeError' : e.message;
const source = (name, extra) => ({
  [Symbol.iterator]() {
    let n = 0;
    return { next(v) { show(name, 'next', v); return { value: n++, done: n > 2 }; }, ...extra };
  },
});
function* over(x) {
  try { show('result', yield* x); } catch (e) { show('caught', failure(e)); } finally { show('finally'); }
  return 'end';
}
let g = over(source('a'));
show(g.next(1)); show(g.next(2)); show(g.next(3)); show(g.next());
g = over(source('b', { return(v) { return { value: v + '!', done: true }; } }));
show(g.next()); show(g.return('r')); show(g.next());
g = over(source('c', { return(v) { show('return', v); return {}; } }));
show(g.next()); show(g.throw(new Error('x')));
g = over(source('d', { throw(e) { return { value: e.message, done: e.message === 'last' }; } }));
show(g.next()); show(g.throw(new Error('more'))); show(g.throw(new Error('last')));
g = over([7, 8]); show(g.next()); show(g.return('r'));
function* inner() { try { yield 1; } finally { return 'mine'; } }
g = over(inner()); show(g.next()); show(g.return('r'));
function* plain() { try { yield 1; yield 2; } catch (e) { show('not caught'); } finally { show('plain finally'); } }
for (const v of plain()) { show(v); break; }

const later = (name, extra) => ({
  [Symbol.asyncIterator]() {
    let n = 0;
    return { async next(v) { show(name, 'next', v); return { value: n++, done: n > 2 }; }, ...extra };
  },
});
async function* wait(x) {
  try { show('result', yield* x); yield 'after'; } catch (e) { show('caught', failure(e)); yield 'handled'; } finally { show('finally'); }
}
const first = (async () => {
  let g = wait(later('e'));
  show(await g.next(1)); show(await g.next(2)); show(await g.next(3)); show(await g.next());
  g = wait(later('f', { async return(v) { return { value: v + '!', done: true }; } }));
  show(await g.next()); show(await g.return(Promise.resolve('bye'))); show(await g.next());
  g = wait(later('g', { async throw(e) { return { value: 'got ' + e.message, done: false }; } }));
  show(await g.next()); show(await g.throw(new Error('t'))); show(await g.return(1));
  g = wait(later('h')); show(await g.next()); show(await g.throw(new Error('t')));
  g = wait([Promise.resolve(1), 2]); show(await g.next()); show(await g.next()); show(await g.next()); show(await g.next());
  g = wait([Promise.reject(new Error('r'))]); show(await g.next()); show(await g.next());
  g = wait(plain()); show(await g.next()); show(await g.return('early'));
  g = wait(wait([5])); show(await g.next()); show(await g.next()); show(await g.next()); show(await g.next());
  try { await wait([1]).return(Promise.reject(new Error('no'))); } catch (e) { show(e.message); }
  const promises = { [Symbol.iterator]() { let n = 0; return { next() { return { value: Promise.resolve(n++), done: n > 2 }; } }; } };
  for await (const v of promises) show(typeof v, v);
  const order = [];
  await Promise.all([
    (async () => { for await (const v of wait([1, 2])) order.push('v' + v); })(),
    (async () => { for (let k = 0; k < 16; k++) { await null; order.push(k); } })(),
  ]);
  show(order.join());
  {
    using a = { [Symbol.dispose]() { show('disposed a'); } };
    await (async () => { await using b = { async [Symbol.asyncDispose]() { show('disposed b'); } }; show('body', typeof b); })();
  }
})();

(async () => {
  await first;
  async function* settled() {
    show(yield Promise.resolve(1));
    try { yield Promise.reject(new Error('rejected')); } catch (e) { show('caught', e.message); }
    try { return Promise.reject(new Error('late')); } catch (e) { return Promise.resolve(e.message); } finally { show('left'); }
  }
  const g = settled(); show(await g.next()); show(await g.next('sent')); show(await g.next());
  const failing = (name) => ({ [Symbol.dispose]() { throw new Error(name); } });
  try { using x = failing('x'), y = failing('y'); throw new Error('body'); } catch (e) {
    show(e instanceof SuppressedError, e.error.message, e.suppressed.error.message, e.suppressed.suppressed.message);
  }
})();
