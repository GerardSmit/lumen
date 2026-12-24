// What a register had before a call that throws, in code that runs in place, on words and behind other calls.
let now = 0, h = 0;
const o = { get x() { if (now % 3 === 1) throw now; return now; } };
const show = v => String(v);
const thrower = n => { if (n % 3 === 1) throw n; return n; };
function single(n) { let w = [n, 1], s = show(w); try { w = o.x; } catch (e) { } return s + show(w); }
function nested(n) { let w = [n, 1], s = show(w); try { try { w = thrower(n); } catch (e) { } } catch (e) { } return s + show(w); }
function text(n) { let w = "abcdefghijklmnopqrstuvwxyz" + n, s = show(w); try { w = o.x; } catch (e) { s += w; } return s + show(w); }
function inner(n, v) { let b = v; try { b = o.x; if (n === 5) throw b; } finally { now += 0; } return b; }
function through(n) { let w = { n }, s = show(w.n); try { w = inner(n, [n, 2]); } catch (e) { s += show(e); } return s + (typeof w === "object" ? show(w.n) : w); }
function left(n) {
  let s = "", u = [n, n], v = [n, n];
  for (let j = 0; j < 5; j++) {
    try {
      try { if (n % 4 === 1) break; } finally { s += show(v); }
      u = (n % 4 ? o : null).x;
    } catch (e) { }
  }
  return s + show(u) + show(v);
}
for (let i = 0; i < 6000; i++) {
  now = i % 61;
  for (const f of [single, nested, text, through, left]) {
    const t = f(now);
    for (let j = 0; j < t.length; j++) h = (h * 33 + t.charCodeAt(j)) % 1000003;
  }
}
console.log(h);
