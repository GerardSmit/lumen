// Reads in loops that are mostly numbers, and sometimes not: absent, undefined or text.
(() => { "use strict";
const P = []; for (let i = 0; i < 6; i++) P.push({ y: i, f: i === 3 ? 1 : undefined, g: i % 2 ? "s" : 2 });
const f = { a: (P) => { let c = 0; for (let i = 0; i < P.length; i++) { const t = P[i]; if (t.f !== void 0) continue; c++; } return c; },
 b: (P) => { let c = 0; for (let i = 0; i < P.length; i++) { const t = P[i]; if (t.f === void 0) c++; } return c; },
 c: (P) => { let c = 0; for (let i = 0; i < P.length; i++) { const t = P[i]; if (t.f === 1) c++; } return c; },
 d: (P) => { let c = 0; for (let i = 0; i < P.length; i++) { const t = P[i]; if (t.g === "s") c++; } return c; },
 e: (P) => { let c = 0; for (let i = 0; i < P.length; i++) { const t = P[i]; const d = t.y - 1; if (d <= 0 || t.f !== void 0) continue; c++; } return c; },
 g: (P) => { let c = 0; for (const t of P) { if (t.f !== void 0) continue; c++; } return c; },
 h: (P) => { let c = 0; for (let i = 0; i < P.length; i++) { const t = P[i]; if (t.f == null) c++; } return c; } };
for (const k of Object.keys(f)) for (let i = 0; i < 2; i++) console.log(k, f[k](P));
})();
(() => { "use strict";
let seed = 5; const rnd = () => { seed = Math.imul(seed, 1103515245) + 12345 >>> 0; return seed / 4294967296; };
const faded = new Map(), pages = new Map();
for (let k = 0; k < 64; k++) { if (k % 5 === 4) continue; const page = new Set(); for (let i = 0; i < 9; i++) page.add({ site: { p: { x: rnd() * 80, y: rnd() * 80 } }, layers: [{ w: 20 + rnd() * 40, h: 30 + rnd() * 50, id: i }], frame: i % 4 === 3 ? 1 : undefined, fade: 0 }); pages.set(k, page); }
const log = [];
function reveal(workplaces) {
  for (const t of faded.keys()) faded.set(t, 0);
  for (const { x, y } of workplaces) {
    const left = Math.max(0, Math.floor((x - 20) / 10)), right = Math.min(7, Math.floor((x + 20) / 10)); const bottom = left + 8 * 6;
    for (let row = left; row <= bottom; row += 8) for (let key = row; key <= row + right - left; key++) {
      const page = pages.get(key); if (!page) continue;
      for (const t of page) {
        const d = t.site.p.y - y; if (d <= 0 || t.frame !== void 0) continue;
        const art = t.layers[0];
        const margin = Math.min(art.w * 0.49 + 14 - Math.abs(t.site.p.x - x), art.h * 0.93 - d - 4);
        const fade = Math.min(5, Math.round(margin / 3));
        if (fade > (faded.get(t) ?? 0)) faded.set(t, fade);
      }
    }
  }
  for (const [t, fade] of faded) { if (!fade) faded.delete(t); if (t.frame !== void 0) continue; if (fade === t.fade) continue; t.fade = fade; log.push(fade + ":" + t.layers[0].id); }
}
for (let r = 0; r < 60; r++) { const w = []; for (let i = 0; i < 6; i++) w.push({ x: rnd() * 80, y: rnd() * 80 }); reveal(w); log.push("size " + faded.size); }
let h = 0; for (const s of log) for (let i = 0; i < s.length; i++) h = Math.imul(h, 31) + s.charCodeAt(i) | 0; console.log(log.length, h); for (let i = 0; i < 12; i++) console.log(log[i]);
})();
(() => { "use strict";
const pages = new Map(); for (let k = 0; k < 6; k++) { const s = new Set(); for (let i = 0; i < 4; i++) s.add({ y: k * 10 + i, w: i + 2, f: i === 3 ? 1 : undefined, a: [{ w: 5 + i }] }); pages.set(k, s); }
const A = (W) => { let c = 0, n = 0; for (const { x, y } of W) { for (let key = x; key <= x + 3; key++) { const page = pages.get(key); if (!page) continue; for (const t of page) { n++; const d = t.y - y; if (d <= 0) continue; c += d; } } } return [c, n]; };
const B = (W) => { let c = 0, n = 0; for (const { x, y } of W) { for (let key = x; key <= x + 3; key++) { const page = pages.get(key); for (const t of page) { n++; const d = t.y - y; if (d <= 0 || t.f !== void 0) continue; c += d; } } } return [c, n]; };
const C = (W) => { let c = 0, n = 0; for (const { x, y } of W) { for (let key = x; key <= x + 3; key++) { n++; c += key * y; } } return [c, n]; };
const D = (W) => { let c = 0, n = 0; for (const { x, y } of W) { const l = x + 1, r = x + 3; for (let row = l; row <= r; row += 1) for (let key = row; key <= row + r - l; key++) { n++; c += key * y; } } return [c, n]; };
const E = (W) => { let c = 0, n = 0; for (const { x, y } of W) { const l = Math.max(0, Math.floor((x - 2) / 1)); for (let row = l; row <= 5; row += 1) { n++; c += row * y; } } return [c, n]; };
const F = (W) => { let c = 0; for (const { x, y } of W) { for (const t of pages.get(1)) { const art = t.a[0]; c += art.w * 0.5 + x; } } return c; };
const G = (W) => { const m = new Map(); for (const { x, y } of W) for (const t of pages.get(1)) { const f = Math.min(5, t.w * y); if (f > (m.get(t) ?? 0)) m.set(t, f); } return m.size; };
const H = (W) => { let c = 0; for (const w of W) c += w.x * w.y; return c; };
const I = (W) => { let c = 0; for (const { x, y } of W) c += x * y; return c; };
const J = (W) => { let c = 0; for (const { x, y } of W) for (let i = 0; i < 3; i++) c += x * y + i; return c; };
const W = [{ x: 1, y: 2 }, { x: 2, y: 5 }, { x: 0, y: 7 }];
for (const [n, f] of Object.entries({ A, B, C, D, E, F, G, H, I, J })) for (let k = 0; k < 2; k++) console.log(n, String(f(W)));
})();
