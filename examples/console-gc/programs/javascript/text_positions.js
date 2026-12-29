// Where searches in texts begin and end, and how many digits a number is spelled with.
const s = 'hello world';
const show = f => { try { console.log(String(f())); } catch (e) { console.log(e.constructor.name); } };
for (const at of [undefined, 0, 1, 2, 5, 8, 10, 10.9, 11, 99, -1, -3, -99, NaN, '4', Infinity, -Infinity, null]) {
  show(() => ['h', 'o', 'd', '', 'world', 'x'].map(n => [s.includes(n, at), s.indexOf(n, at), s.lastIndexOf(n, at), s.startsWith(n, at), s.endsWith(n, at)].join()).join(' '));
  show(() => [s.substr(at), s.substr(at, 2), s.substr(-4, at), s.substring(at, 4), s.slice(at), s.slice(-4, at)].join('|'));
  for (const n of [0, 1.255, -1234.5678, 1e21, NaN, Infinity]) {
    show(() => n.toFixed(at)); show(() => n.toExponential(at)); show(() => n.toPrecision(at));
  }
}
for (const digits of [20, 21, 100, 101]) { show(() => (1.1).toFixed(digits)); show(() => (1.1).toExponential(digits)); show(() => (1.1).toPrecision(digits)); show(() => NaN.toFixed(digits)); show(() => NaN.toPrecision(digits)); }
show(() => s.includes(/h/)); show(() => 'aé😀b'.includes('b', 4)); show(() => 'aé😀b'.includes('b', 5)); show(() => 'aé😀b'.substr(-3, 2) === '😀');
