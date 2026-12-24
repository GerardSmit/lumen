const o = { n: 0, get x() { if (this.n % 3 === 1) throw this.n; return this.n; } }, p = { x: 5 };
function first(q, n) { let b = n * 2.5, s = 0; try { b = q.x; } catch (e) { s = b + e; } return s + b; }
function textual(q, n) { let b = "t" + n; try { b = q.x; } catch (e) { return b + e; } return b; }
function looped(q, m) { let b = 1, c = "c", s = 0; for (let i = 0; i < m; i++) { q.n = i; b = i + 0.5; c = "k" + (i & 7); try { b = q.x; c = q.y.z; } catch (e) { s += b * 3 + c.length + (typeof e === "number" ? e : 7); } finally { s = (s + b) % 1e6; } } return s; }
function arith(v, n) { let r = n; try { r = v + 1; } catch (e) { return "c" + r; } return "" + r; }
function elem(a, i) { let r = i; try { r = a[i][0]; } catch (e) { return "c" + r; } return "" + r; }
function both(q, n) { let a = n, b = n + 1; try { try { a = q.x; } finally { b = a; a = q.w.v; } } catch (e) { return a + ":" + b; } return a + "!" + b; }
function des(q, n) { let a = n, b = -n; try { [a, b] = q; } catch (e) { return a + "/" + b; } return a + "," + b; }
function again(q, n) { let k = 0, v = n; for (;;) { try { v = q.x; return v + k; } catch (e) { k += v; v = k; q.n++; } } }
const bad = { [Symbol.toPrimitive]() { throw 1; } };
let h = 0; function mix(s) { s = String(s); for (let j = 0; j < s.length; j++) h = (h * 33 + s.charCodeAt(j)) % 1000003; }
function* it(n) { yield n; if (n % 2) throw n; yield 9; }
for (let i = 0; i < 4000; i++) { o.n = i; const q = i % 5 ? o : p; mix(first(q, i)); mix(textual(q, i)); mix(arith(i % 4 ? i : bad, i)); mix(elem([[1], null, [2]], i % 4)); mix(both(i % 2 ? { x: 1 } : { x: 2, w: { v: 3 } }, i)); mix(des(i % 7 ? it(i) : [1, 2], i)); o.n = i; mix(again(o, i)); }
console.log(h); for (let r = 0; r < 12; r++) mix(looped(o, 300)); console.log(h);
