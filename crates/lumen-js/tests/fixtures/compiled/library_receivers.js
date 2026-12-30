// Built-in methods as values: called on something else than what they were read from.
const attempt = (run) => {
  try {
    const value = run();
    return JSON.stringify(value === undefined ? 'nothing' : value);
  } catch (error) { return error.name; }
};
function rest() { return [].slice.call(arguments, 1); }
function joined() { return Array.prototype.join.call(arguments, '-'); }
const like = () => ({ length: 3, 0: 'c', 1: 'b', 2: 'a' });
const changed = (name, ...args) => {
  const on = like();
  return attempt(() => Array.prototype[name].call(on, ...args)) + ' ' + JSON.stringify(on);
};
const { slice, map, push } = Array.prototype;
const has = {}.hasOwnProperty;

for (let i = 0; i < 200; i++) {
  const lines = [
    attempt(() => [rest(1, 2, 3), joined('a', 'b')]),
    attempt(() => [7].map.call([1, 2], (x) => x + 1)),
    attempt(() => slice.call('text', 1, 3)),
    attempt(() => map.call(like(), (x, at) => x + at)),
    attempt(() => { const list = [1]; push.call(list, 2, 3); return list; }),
    attempt(() => has.call({ a: 1 }, 'a')),
    attempt(() => 'x'.toUpperCase.call('abc')),
    attempt(() => Array.prototype.concat.call({ a: 1 }, [2], 3)),
    attempt(() => Map.prototype.get.call(new Map([[1, 2]]), 1)),
    attempt(() => slice(1)),
    attempt(() => slice.call(null)),
    attempt(() => ''.trim.call(undefined)),
    attempt(() => [].slice.call(5)),
    changed('push', 'd'), changed('pop'), changed('shift'), changed('reverse'), changed('sort'), changed('splice', 0, 1),
    attempt(() => [[].slice === slice, slice === 'a'.slice, 'a'.slice === String.prototype.slice]),
    attempt(() => ['slice' in Array.prototype, Array.prototype.hasOwnProperty('map'), Object.keys(Array.prototype).length]),
    attempt(() => { const o = { slice, length: 2, 0: 5, 1: 6 }; return o.slice(1); }),
    slice.name + ' ' + String(slice).split('(')[0],
  ];
  if (i === 199) for (const line of lines) console.log(line);
}

delete Array.prototype.flat;
console.log(attempt(() => [typeof [].flat, 'flat' in []]));
