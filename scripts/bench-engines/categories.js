// One small program per category of work, so that a change that makes one of them slower shows up. Each gives
// a value that depends on everything it computes. categories.py compares engines with it.
(() => {
  "use strict";
  const now = globalThis.performance ? () => performance.now() : () => Date.now();
  // How long the loops are comes from where no compiler knows it, and with each run: one may work out the result
  // of a loop without going round, or keep that of a function without calling it again.
  const lengths = [1000, 1000].map((n) => now() < 0 ? 1 : n), N = lengths[0];
  class Point { constructor(x, y) { this.x = x; this.y = y; } get sum() { return this.x + this.y; } plus(o) { return new Point(this.x + o.x, this.y + o.y); } }
  class Point3 extends Point { constructor(x, y, z) { super(x, y); this.z = z; } plus(o) { return new Point3(this.x + o.x, this.y + o.y, this.z + (o.z ?? 0)); } }
  const mix = (a, b, t) => a + (b - a) * t;
  const hash = (a, b) => { let n = a ^ Math.imul(b, 521288629); n = Math.imul(n ^ n >>> 16, 2146121005); return (n ^ n >>> 15) >>> 0; };
  const kinds = [{ a: 1 }, { a: 1, b: 2 }, { b: 3, a: 4 }, { a: 5, c: 6, d: 7 }, { d: 8, a: 9 }];
  const people = Array.from({ length: N }, (_, i) => ({ id: i, age: hash(i, 7) % 90, name: "n" + i % 50, tags: [i % 3, i % 5] }));
  const byId = new Map(people.map((p) => [p.id, p])), ages = new Set(people.map((p) => p.age));
  const text = people.map((p) => p.name + " " + p.age).join(","), json = JSON.stringify(people.slice(0, 200));
  function* upTo(n) { for (let i = 0; i < n; i++) yield i; }
  const tests = {
    "numbers": (N) => { let s = 0; for (let i = 0; i < N * 20; i++) s = s * 0.5 + i / 3 - (i % 7); return s; },
    "integers": (N) => { let s = 0; for (let i = 0; i < N * 20; i++) s = hash(s, i); return s; },
    "math": (N) => { let s = 0; for (let i = 0; i < N * 10; i++) { const x = i / 100; s += Math.floor(x) + Math.round(x) + Math.abs(s - x) + Math.sqrt(x) + Math.hypot(x, 1); s %= 1000; } return s; },
    "clamp": (N) => { let s = 0; for (let i = 0; i < N * 10; i++) s += Math.max(0, Math.min(1, (i - 5000) / 1000)) + Math.min(s, i, 5) * Math.SQRT2; return s; },
    "trigonometry": (N) => { let s = 0; for (let i = 0; i < N * 5; i++) s += Math.sin(i) * Math.cos(i) + Math.atan2(i, s); return s; },
    "calls": (N) => { let s = 0; for (let i = 0; i < N * 20; i++) s = mix(s, i, 0.25); return s; },
    "closures": (N) => { let n = 0; const add = (k) => { n += k; }, make = (k) => () => k + n; let s = 0; for (let i = 0; i < N * 5; i++) { add(i); s += make(i)(); } return s; },
    "recursion": (N) => { const fib = (n) => n < 2 ? n : fib(n - 1) + fib(n - 2); return fib(20); },
    "default and rest": (N) => { const f = (a, b = 2, ...r) => a + b + r.length; let s = 0; for (let i = 0; i < N * 3; i++) s += f(i) + f(i, 1) + f(i, 1, 2, 3); return s; },
    "literals": (N) => { let p = { x: 0, y: 0 }; for (let i = 0; i < N * 10; i++) p = { x: p.x + 1, y: p.y - i }; return p.x + p.y; },
    "classes": (N) => { let p = new Point(0, 0); for (let i = 0; i < N * 5; i++) p = p.plus(i & 1 ? new Point(i, 1) : new Point3(1, i, 2)); return p.x + p.y; },
    "getters": (N) => { const p = new Point(1, 2); let s = 0; for (let i = 0; i < N * 10; i++) { p.x = i; s += p.sum; } return s; },
    "fields of many shapes": (N) => { let s = 0; for (let i = 0; i < N * 10; i++) s += kinds[i % 5].a; return s; },
    "absent fields": (N) => { let s = 0; for (let i = 0; i < N * 10; i++) { const k = kinds[i % 5]; if (k.none === undefined) s++; s += k.b ?? 1; if (k.e?.f) s--; } return s; },
    "destructuring": (N) => { let s = 0; for (const { id, age, tags: [a, b] } of people) s += id * a + age * b; return s; },
    "list elements": (N) => { const l = []; for (let i = 0; i < N * 10; i++) l.push(i * 2); let s = 0; for (let i = 0; i < l.length; i++) s += l[i]; while (l.length) s -= l.pop(); return s; },
    "list callbacks": (N) => people.filter((p) => p.age > 30).map((p) => p.age * 2).reduce((a, b) => a + b, 0) + (people.some((p) => p.id === 900) ? 1 : 0) + people.find((p) => p.id === 800).age + people.findIndex((p) => p.age > 88),
    "list copies": (N) => { let s = 0; for (let i = 0; i < 40; i++) { const l = people.slice(i, 500); l.splice(3, 2, people[0]); s += l.concat(people).length + [...l].length + l.indexOf(people[400]) + (l.includes(people[499]) ? 1 : 0); } return s; },
    "sort": (N) => { const l = people.map((p) => p.age); l.sort((a, b) => a - b); return l[0] + l[500] * 2 + l[999] * 3 + people.slice().sort((a, b) => a.age - b.age || a.id - b.id)[10].id; },
    "nested lists": (N) => { const g = Array.from({ length: 60 }, (_, y) => Array.from({ length: 60 }, (_, x) => x ^ y)); let s = 0; for (let y = 1; y < 59; y++) for (let x = 1; x < 59; x++) s += g[y - 1][x] + g[y + 1][x] - g[y][x - 1] * g[y][x + 1]; return s; },
    "typed arrays": (N) => { const a = new Float32Array(N * 4), b = new Uint8Array(N * 4); for (let i = 0; i < a.length; i++) a[i] = i * 0.25; for (let i = 0; i < b.length; i++) b[i] = a[i] + 0.5; const c = new Uint8Array(b.length); c.set(b.subarray(10), 5); let s = 0; for (let i = 0; i < c.length; i++) s += c[i]; return s; },
    "maps": (N) => { let s = 0; for (let i = 0; i < N * 5; i++) s += byId.get(i % 1200)?.age ?? 0; const m = new Map(); for (let i = 0; i < N * 2; i++) { const k = i % 100; m.set(k, (m.get(k) ?? 0) + i); } for (const [k, v] of m) s += k * v; return s; },
    "sets": (N) => { let s = 0; for (let i = 0; i < N * 5; i++) if (ages.has(i % 200)) s++; const d = new Set(); for (let i = 0; i < N * 2; i++) { d.add(i % 300); if (i % 3 === 0) d.delete(i % 150); } for (const v of d) s += v; return s; },
    "object keys": (N) => { const o = {}; for (const p of people) o[p.name] = (o[p.name] ?? 0) + p.age; let s = 0; for (const k of Object.keys(o)) s += o[k]; for (const [k, v] of Object.entries(o)) s += k.length * v; for (const k in o) if (Object.hasOwn(o, k)) s++; return s + Object.keys({ ...o, z: 1 }).length; },
    "text building": (N) => { let t = ""; for (let i = 0; i < N * 3; i++) t += i + (i % 2 ? "a" : `${i * 2}:`); return t.length + t.charCodeAt(500); },
    "text reading": (N) => { let s = 0; for (let i = 0; i < text.length; i++) s = s * 31 + text.charCodeAt(i) | 0; for (const w of text.split(",")) s += w.startsWith("n1") ? 1 : w.indexOf(" "); return s + text.toUpperCase().length; },
    "regular expressions": (N) => text.replace(/n(\d+) (\d+)/g, "$2-$1").length + [...text.matchAll(/\d+/g)].length,
    "json": (N) => JSON.stringify(JSON.parse(json)).length,
    "iterators": (N) => { let s = 0; for (const v of upTo(N * 2)) s += v; for (const [i, p] of people.entries()) s += i * p.age; const [a, b, ...r] = upTo(20); return s + a + b + r.length; },
    "exceptions": (N) => { let s = 0; for (let i = 0; i < N; i++) try { if (i % 4 === 0) throw new Error("e" + i); s += i; } catch (e) { s += e.message.length; } finally { s++; } return s; },
    "switch and text keys": (N) => { let s = 0; for (let i = 0; i < N * 5; i++) switch (people[i % N].name) { case "n1": s += 1; break; case "n2": s += 2; break; case "n49": s += 3; break; default: s -= 1; } return s; },
    "short-lived graphs": (N) => { let s = 0; for (let k = 0; k < 20; k++) { const nodes = []; for (let i = 0; i < 100; i++) nodes.push({ i, next: nodes[i - 1], back: null }); for (const n of nodes) if (n.next) n.next.back = n; s += nodes[50].back.i; } return s; },
  };
  const results = [];
  for (const name of Object.keys(tests)) {
    const f = tests[name];
    let start = now(), value = f(N);
    const first = now() - start;
    // The clock can be coarse: time as many runs together as take a while, once the code is warm.
    let runs = 1, took = 0, left = 60;
    for (;;) {
      start = now();
      for (let i = 0; i < runs; i++) if (!Object.is(f(lengths[i & 1]), value)) value = "unstable";
      took = now() - start;
      left -= took;
      if (took >= 20 && left <= 0) break;
      if (took < 20) runs *= took < 4 ? 4 : 2;
    }
    if (typeof value === "number") value = value.toPrecision(9);
    results.push(["C", name, first.toFixed(4), (took / runs).toFixed(5), value].join("\t"));
  }
  console.log(results.join("\n"));
})();
