(function () {
  let seed = 1;
  const rnd = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  class Vec { constructor(x, y) { this.x = x; this.y = y; } add(o) { return new Vec(this.x + o.x, this.y + o.y); } len2() { return this.x * this.x + this.y * this.y; } }
  class Entity { constructor(i) { this.pos = new Vec(i, i); this.vel = new Vec(1, 0.5); this.hp = 100; } update(dt) { this.pos.x += this.vel.x * dt; this.pos.y += this.vel.y * dt; if (this.pos.x > 500) this.pos.x = 0; return this.hp; } }
  class Enemy extends Entity { update(dt) { super.update(dt); this.hp = this.hp > 1 ? this.hp - 1 : 100; return this.hp; } }
  const tests = {
    loop() { let s = 0; for (let i = 0; i < 3000000; i++) s = (s + i * 3) % 1000003; return s; },
    calls() { const fib = (n) => (n < 2 ? n : fib(n - 1) + fib(n - 2)); return fib(27); },
    nbody() {
      const b = []; seed = 1; for (let i = 0; i < 5; i++) b.push({ x: rnd(), y: rnd(), z: rnd(), vx: 0, vy: 0, vz: 0, m: rnd() + 1 });
      for (let n = 0; n < 20000; n++) {
        for (let i = 0; i < 5; i++) { const a = b[i]; for (let j = i + 1; j < 5; j++) { const c = b[j]; const dx = a.x - c.x, dy = a.y - c.y, dz = a.z - c.z; const d = dx * dx + dy * dy + dz * dz + 0.01; const m = 0.001 / (d * Math.sqrt(d)); a.vx -= dx * c.m * m; a.vy -= dy * c.m * m; a.vz -= dz * c.m * m; c.vx += dx * a.m * m; c.vy += dy * a.m * m; c.vz += dz * a.m * m; } }
        for (let i = 0; i < 5; i++) { const a = b[i]; a.x += a.vx * 0.001; a.y += a.vy * 0.001; a.z += a.vz * 0.001; }
      }
      return b[0].x.toFixed(6);
    },
    matrix() { const n = 90, mk = () => Array.from({ length: n }, (_, i) => Array.from({ length: n }, (_, j) => i * 0.5 + j)); const a = mk(), b = mk(), c = mk(); for (let i = 0; i < n; i++) for (let j = 0; j < n; j++) { let s = 0; for (let k = 0; k < n; k++) s += a[i][k] * b[k][j]; c[i][j] = s; } return c[n - 1][n - 1]; },
    typedArray() { const n = 1000000, a = new Uint8Array(n); let c = 0; for (let i = 2; i < n; i++) { if (a[i] === 0) { c++; for (let j = i * 2; j < n; j += i) a[j] = 1; } } return c; },
    entities() { const l = []; for (let i = 0; i < 1000; i++) l.push(i % 3 ? new Entity(i) : new Enemy(i)); let s = 0; for (let f = 0; f < 200; f++) for (const e of l) s += e.update(0.016); return s; },
    alloc() { const mk = (d) => (d === 0 ? { l: null, r: null } : { l: mk(d - 1), r: mk(d - 1) }); const ck = (t) => (t.l === null ? 1 : 1 + ck(t.l) + ck(t.r)); let s = 0; for (let i = 0; i < 8; i++) s += ck(mk(13)); return s; },
    vectors() { let p = new Vec(0, 0); const v = new Vec(0.5, 0.25); for (let i = 0; i < 300000; i++) p = p.add(v); return p.len2(); },
    closures() { const a = Array.from({ length: 1000 }, (_, i) => i); let s = 0; for (let i = 0; i < 150; i++) s += a.map((x) => x * 2).filter((x) => x % 3 === 0).reduce((p, x) => p + x, i); return s; },
    sort() { seed = 7; const a = Array.from({ length: 60000 }, rnd); a.sort((x, y) => x - y); return a[30000].toFixed(8); },
    strings() { let o = ""; for (let i = 0; i < 60000; i++) o += "item" + i + ","; const p = o.split(","); let n = 0; for (const s of p) n += s.toUpperCase().indexOf("9") + s.length; return n + o.length; },
    map() { const m = new Map(); for (let i = 0; i < 100000; i++) m.set("k" + (i % 5000), (m.get("k" + (i % 5000)) || 0) + i); let s = 0; for (const [k, v] of m) s += v + k.length; return s; },
    json() { const d = Array.from({ length: 4000 }, (_, i) => ({ id: i, name: "unit " + i, pos: [i * 0.5, i * 0.25, 1], tags: ["a", "b"], alive: i % 2 === 0 })); let n = 0; for (let i = 0; i < 4; i++) { const t = JSON.stringify(d); n += t.length + JSON.parse(t).length; } return n; },
    regexp() { const t = "foo=12; bar=abc; mail me@example.com or you@test.org; ".repeat(400); let n = 0; for (let i = 0; i < 4; i++) { n += (t.match(/\b[\w.]+@[\w.]+\.\w+\b/g) || []).length; n += t.replace(/(\w+)=(\w+)/g, "$2:$1").length; } return n; },
  };
  for (const name of Object.keys(tests).filter((n) => typeof ONLY === 'undefined' || ONLY === n)) {
    const f = tests[name]; let best = Infinity, r, wrong; const end = Date.now() + 1500; let rounds = 0;
    do { const k = Math.max(1, Math.round(60 / Math.max(1, best === Infinity ? 60 : best))); const t = Date.now(); for (let i = 0; i < k; i++) { const v = f(); if (r === undefined) r = v; else if (v !== r) wrong = v; } best = Math.min(best, (Date.now() - t) / k); rounds++; } while (Date.now() < end || rounds < 3);
    console.log("R " + name + " " + best.toFixed(3) + " " + (wrong === undefined ? r : r + "/" + wrong));
  }
})();
