// Arithmetic over arrays, typed arrays and small objects: matrices, an FFT, a grid flow solver,
// ray casting, sieves, hashing.
const N = 64;
const a = [], b = [], c = [];
for (let i = 0; i < N; i++) { a.push([]); b.push([]); c.push(new Array(N).fill(0)); for (let j = 0; j < N; j++) { a[i].push(i + j * 0.5); b[i].push(i - j); } }
for (let r = 0; r < 4; r++) for (let i = 0; i < N; i++) for (let j = 0; j < N; j++) { let s = 0; for (let k = 0; k < N; k++) s += a[i][k] * b[k][j]; c[i][j] = s; }
function fft(re, im, inverse) {
  const n = re.length;
  for (let i = 1, j = 0; i < n; i++) { let bit = n >> 1; for (; j & bit; bit >>= 1) j ^= bit; j ^= bit; if (i < j) { [re[i], re[j]] = [re[j], re[i]]; [im[i], im[j]] = [im[j], im[i]]; } }
  for (let len = 2; len <= n; len <<= 1) {
    const angle = (2 * Math.PI / len) * (inverse ? -1 : 1), wr = Math.cos(angle), wi = Math.sin(angle);
    for (let i = 0; i < n; i += len) {
      let r = 1, m = 0;
      for (let k = 0; k < len / 2; k++) {
        const p = i + k, q = p + len / 2, xr = re[q] * r - im[q] * m, xi = re[q] * m + im[q] * r;
        re[q] = re[p] - xr; im[q] = im[p] - xi; re[p] += xr; im[p] += xi;
        const t = r * wr - m * wi; m = r * wi + m * wr; r = t;
      }
    }
  }
}
const re = new Float64Array(2048), im = new Float64Array(2048);
for (let i = 0; i < 2048; i++) re[i] = Math.sin(i * 0.1) + (i % 5);
for (let i = 0; i < 24; i++) fft(re, im, i % 2 === 1);
const size = 96, row = size + 2;
let u = new Float32Array(row * row), v = new Float32Array(row * row);
for (let i = 0; i < u.length; i++) u[i] = i % 13;
for (let step = 0; step < 60; step++) {
  for (let y = 1; y <= size; y++) { let at = y * row; for (let x = 1; x <= size; x++) { const k = at + x; v[k] = (u[k] + 0.2 * (v[k - 1] + u[k + 1] + v[k - row] + u[k + row])) / 1.8; } }
  [u, v] = [v, u];
}
class Vec {
  constructor(x, y, z) { this.x = x; this.y = y; this.z = z; }
  add(o) { return new Vec(this.x + o.x, this.y + o.y, this.z + o.z); }
  scale(s) { return new Vec(this.x * s, this.y * s, this.z * s); }
  minus(o) { return new Vec(this.x - o.x, this.y - o.y, this.z - o.z); }
  dot(o) { return this.x * o.x + this.y * o.y + this.z * o.z; }
  unit() { return this.scale(1 / Math.sqrt(this.dot(this))); }
}
const spheres = [];
for (let i = 0; i < 6; i++) spheres.push({ center: new Vec(i - 3, Math.sin(i), 6 + i * 0.4), radius: 0.8 + i * 0.05, color: i / 6 });
const cast = (origin, direction, depth) => {
  let best = Infinity, hit = null;
  for (const s of spheres) {
    const l = s.center.minus(origin), t = l.dot(direction), d = l.dot(l) - t * t, r = s.radius * s.radius;
    if (t < 0 || d > r) continue;
    const near = t - Math.sqrt(r - d);
    if (near > 1e-4 && near < best) { best = near; hit = s; }
  }
  if (hit === null) return 0.1 + Math.max(0, direction.y) * 0.4;
  const p = origin.add(direction.scale(best)), n = p.minus(hit.center).unit();
  const light = Math.max(0, n.dot(new Vec(0.5, 0.7, -0.5)));
  return depth === 0 ? light * hit.color : 0.7 * light * hit.color + 0.3 * cast(p, direction.minus(n.scale(2 * direction.dot(n))), depth - 1);
};
let shade = 0;
for (let y = 0; y < 110; y++) for (let x = 0; x < 110; x++) shade += cast(new Vec(0, 0, 0), new Vec((x - 55) / 55, (55 - y) / 55, 1.4).unit(), 2);
const sieve = new Uint8Array(400000);
let primes = 0;
for (let i = 2; i < sieve.length; i++) { if (sieve[i]) continue; primes++; for (let j = i * 2; j < sieve.length; j += i) sieve[j] = 1; }
let h = 0x811c9dc5;
for (let i = 0; i < 300000; i++) h = Math.imul(h ^ (i & 255), 0x01000193) >>> 0;
const sorted = Array.from({ length: 20000 }, (_, i) => (i * 7919) % 20011).sort((x, y) => x - y);
console.log('numbers', c[5][7], re[10].toFixed(6), v[row * 40 + 40].toFixed(4), shade.toFixed(6), primes, h, sorted[777]);
