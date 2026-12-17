const log = [];
const note = (s) => log.push(s);

const sleep = (v) => new Promise((resolve) => resolve(v));

async function worker(name, rounds) {
  for (let i = 0; i < rounds; i++) {
    await sleep(i);
    note(name + i);
  }
  return name + ':done';
}

async function failing() {
  await sleep(0);
  throw new Error('boom');
}

note('start');
const p1 = worker('a', 3);
const p2 = worker('b', 2);
Promise.resolve().then(() => note('then1')).then(() => note('then2'));
queueMicrotaskLike(() => note('micro'));
note('sync-end');

function queueMicrotaskLike(f) { Promise.resolve().then(f); }

(async () => {
  const results = await Promise.all([p1, p2]);
  note(results.join('|'));
  try {
    await failing();
  } catch (e) {
    note('caught ' + e.message);
  } finally {
    note('finally');
  }
  const settled = await Promise.allSettled([sleep(1), failing()]);
  note(settled.map((s) => s.status).join(','));
  const first = await Promise.race([sleep('fast'), new Promise(() => {})]);
  note(first);
  console.log(log.join(' '));
})();
