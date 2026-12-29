// Copies and parts of long lists, any of which changes after. The same is done to lists that are made one element
// at a time.
let seed = 12345;
function next(n) { seed = (seed * 1103515245 + 12345) & 0x7fffffff; return (seed >> 8) % n; }
function item(i) { const k = next(6); return k === 0 ? i : k === 1 ? 't' + i : k === 2 ? { id: i } : k === 3 ? null : k === 4 ? i / 3 : [i]; }
function show(v) { return v === null || v === undefined ? String(v) : Array.isArray(v) ? '[' + v.length + ']' : typeof v === 'object' ? '#' + v.id : String(v); }
let hash = 0;
function note(text) { for (let i = 0; i < text.length; i++) hash = (hash * 31 + text.charCodeAt(i)) | 0; }
const lists = [];
for (let i = 0; i < 8; i++) { const l = []; const n = 60 + next(400); for (let k = 0; k < n; k++) l.push(item(k)); lists.push(l); }
const shadow = lists.map((l) => { const c = []; for (let i = 0; i < l.length; i++) c.push(l[i]); return c; });
function same(a, b) { if (a.length !== b.length) return false; for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false; return true; }
function plain(l, from, to) { const c = []; for (let i = from; i < to; i++) c.push(l[i]); return c; }
let bad = 0;
for (let round = 0; round < 4000; round++) {
  const a = next(8), b = next(8), kind = next(16);
  const l = lists[a], s = shadow[a];
  if (kind === 0) { lists[b] = [...l]; shadow[b] = plain(s, 0, s.length); }
  else if (kind === 1) { lists[b] = l.slice(); shadow[b] = plain(s, 0, s.length); }
  else if (kind === 2) { const f = next(s.length + 1); lists[b] = l.slice(f); shadow[b] = plain(s, f, s.length); }
  else if (kind === 3) { const f = next(s.length + 1), t = f + next(s.length - f + 1); lists[b] = l.slice(f, t); shadow[b] = plain(s, f, t); }
  else if (kind === 4 && s.length) { const at = next(s.length), v = item(round); l[at] = v; s[at] = v; }
  else if (kind === 5) { const v = item(round); note(show(l.push(v))); s[s.length] = v; }
  else if (kind === 6) { note(show(l.pop())); if (s.length) s.length--; }
  else if (kind === 7) { const at = next(s.length + 1), n = next(4), v = item(round); const old = l.splice(at, n, v);
    const c = plain(s, 0, at); c.push(v); for (let i = at + n; i < s.length; i++) c.push(s[i]); shadow[a] = c; note(old.map(show).join()); }
  else if (kind === 8) { l.reverse(); const c = []; for (let i = s.length - 1; i >= 0; i--) c.push(s[i]); shadow[a] = c; }
  else if (kind === 9) { note(show(l.shift())); shadow[a] = plain(s, s.length ? 1 : 0, s.length); }
  else if (kind === 10) { const v = item(round); l.unshift(v); shadow[a] = [v].concat(s); }
  else if (kind === 11 && s.length + shadow[b].length < 900) { const o = shadow[b]; lists[b] = l.concat(lists[b]); const c = plain(s, 0, s.length); for (let i = 0; i < o.length; i++) c.push(o[i]); shadow[b] = c; }
  else if (kind === 12) { const k = next(s.length + 1); note(show(l.indexOf(s[k])) + l.includes(s[k])); }
  else if (kind === 13 && s.length > 20) { const n = next(s.length); l.length = n; shadow[a] = plain(s, 0, n); }
  else if (kind === 14) { const n = next(120); for (let i = 0; i < n; i++) { const v = item(i); l.push(v); s.push(v); } }
  else if (kind === 15) { l.sort((x, y) => (show(x) < show(y) ? -1 : show(x) > show(y) ? 1 : 0)); const c = plain(s, 0, s.length); c.sort((x, y) => (show(x) < show(y) ? -1 : show(x) > show(y) ? 1 : 0)); shadow[a] = c; }
  if (lists[a].length > 1200) { lists[a].length = 500; shadow[a] = plain(shadow[a], 0, 500); }
  if (!same(lists[a], shadow[a]) || !same(lists[b], shadow[b])) { bad++; if (bad < 5) console.log('round ' + round + ' kind ' + kind); }
}
for (const l of lists) note(l.map(show).join());
console.log(bad + ' ' + hash);
