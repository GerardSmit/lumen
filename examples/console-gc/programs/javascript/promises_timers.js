const log = [];
const note = (s) => log.push(s);
Promise.resolve().then(() => note('micro 1')).then(() => note('micro 2'));
queueMicrotask(() => note('queued'));
(async () => {
  note('async start');
  await null;
  note('async after await');
  await new Promise((r) => r());
  note('async after promise');
})();
note('sync end');
const later = (v, rounds) => {
  let p = Promise.resolve(v);
  for (let i = 0; i < rounds; i++) p = p.then((x) => x);
  return p;
};
Promise.all([later('a', 3), later('b', 1), 3]).then((v) => note('all ' + v.join('')));
Promise.race([later('slow', 6), later('fast', 2)]).then((v) => note('race ' + v));
Promise.allSettled([Promise.reject(new Error('x')), 1]).then((r) => note('settled ' + r.map((x) => x.status).join(',')));
Promise.any([Promise.reject(1), later('any', 2)]).then((v) => note('any ' + v));
const { promise, resolve } = (() => { let resolve; const promise = new Promise((r) => { resolve = r; }); return { promise, resolve }; })();
promise.then((v) => note('resolvers ' + v));
resolve('ok');
later(0, 12).then(() => console.log(log.join('\n')));
