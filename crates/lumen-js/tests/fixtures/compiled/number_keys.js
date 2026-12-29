const out = [];
const say = (...parts) => out.push(parts.map(String).join(' '));

// Whole numbers, both zeros, fractions, big numbers and NaN as keys, first of a map and then of a set.
function counted(map, n) {
  let found = 0, sum = 0;
  for (let i = -3; i < n; i++) {
    if (map.has(i)) { found++; sum += map.get(i); }
    map.set(i, i * 2);
    sum += i;
  }
  return found + '/' + sum + '/' + map.size;
}
const map = new Map([[1, 10], [2, 20], ['3', 30], [-0, 40]]);
say(counted(map, 20), counted(map, 40), [...map.keys()].slice(0, 6));

function strange(set, keys) {
  let seen = '';
  for (const k of keys) {
    const had = set.has(k);
    set.add(k);
    seen += had ? 'y' : 'n';
    seen += set.has(k) && set.delete(k) ? 'd' : '-';
    seen += set.delete(k) ? 'D' : '.';
    set.add(k);
  }
  return seen;
}
const odd = [0, -0, 1.5, NaN, NaN, 2 ** 53, 2 ** 53 + 2, -(2 ** 53), Infinity, 1, 1e21, '1', true, null, undefined, 1];
say(strange(new Set(), odd), strange(new Set(odd), odd));

// The key and the answer are read again after the call.
function reused(set, n) {
  let total = 0, flags = 0;
  for (let i = 0; i < n; i++) {
    const key = (i * 7) % 50;
    const had = set.has(key);
    if (!had) set.add(key);
    total += key + (had ? 100 : 1);
    if (had === set.has(key)) flags++;
    if (set.delete(key + 25) || !had) total += key;
  }
  return total + ':' + flags + ':' + set.size;
}
say(reused(new Set(), 120), reused(new Set([1, 2, 3, 30]), 200));

// Zero is one key, and it comes back as the positive one.
const zeros = new Set();
for (let i = -2; i <= 2; i++) zeros.add(i * 0);
say(zeros.size, 1 / [...zeros][0]);

// Entries that are gone while the set is walked, and numbers of entries with gaps after it grew.
function shrinking(n) {
  const set = new Set();
  for (let i = 0; i < n; i++) { set.add(i % 300); if (i % 3 === 0) set.delete(i % 150); }
  let sum = 0, steps = 0;
  for (const v of set) {
    sum += v * ++steps;
    if (v % 7 === 0) set.delete(v + 1);
    if (v < 5) set.add(1000 + v);
    if (steps > 2000) break;
  }
  let both = 0;
  for (const a of set) { for (const b of set) { if (a === b) both++; if (b > a) break; } }
  return sum + ' ' + steps + ' ' + both + ' ' + set.size;
}
say(shrinking(2000), shrinking(500), shrinking(40));

const pairs = new Map();
for (let i = 0; i < 400; i++) { pairs.set(i, 'v' + i); if (i % 2) pairs.delete(i - 1); }
let text = 0;
for (const [k, v] of pairs) { text += k * v.length; pairs.delete(k); if (k === 399) pairs.set(-1, 'last'); }
say(text, pairs.size);

// Methods that the program put there itself, and things that are no maps.
class Loud extends Set { has(k) { return 'own ' + k; } add(k) { return super.add(k * 2); } }
const loud = new Loud();
for (let i = 0; i < 3; i++) loud.add(i);
say(loud.has(4), [...loud]);
function asks(on, n) { let s = ''; for (let i = 0; i < n; i++) s += on.has(i); return s; }
say(asks({ has: i => i > 1 }, 4), asks(new Set([2]), 4), asks(new Map([[3, 0]]), 4));
for (const bad of [undefined, 5, {}]) {
  try { asks(bad, 2); say('no error'); } catch (e) { say(e instanceof TypeError); }
}
function tries(set, n) {
  let k = 0;
  try { for (; k < n; k++) { set.add(k); if (set.has(n - 3) && set.delete(k)) throw new Error('at ' + k); } }
  catch (e) { return e.message + ' ' + k + ' ' + set.size; }
  return 'none';
}
say(tries(new Set(), 10), tries(new Set([9]), 3));

// Tests of texts give their answer in the same way.
function texts(words, at) {
  let n = 0;
  for (const w of words) {
    const starts = w.startsWith(at), ends = w.endsWith(at);
    if (starts && ends) n += 100; else if (starts || w.includes(at)) n += 10;
    if (ends !== starts) n++;
  }
  return n;
}
say(texts(['abc', 'cab', 'aba', 'xyz', '', 'a'], 'a'), texts(['abc'], ''), texts(['\u{1f642}a', 'a\u{1f642}'], '\u{1f642}'));
console.log(out.join('\n'));
