// The uncommon conversion still handles every exponent, the sign
// bit and nonfinite numbers. Check in both nested and simple calls.
function word(x) { return x ^ Math.imul(x + 1, 21) ^ (x >>> 9) }
function pair(a, b) { return (word(a) >>> 0) + (word(b) | 0) }
const edge = [0, -0, 0.99, -0.99, NaN, Infinity, -Infinity, 2 ** 31, 2 ** 32 - 1]
for (let i = 50; i < 87; i++) {
  for (const sign of [-1, 1]) edge.push(sign * (2 ** i + 2 ** (i - 50) * 7))
}
const out = []
for (let i = 0; i < 240; i++) {
  const x = edge[i % edge.length], y = edge[(i + 19) % edge.length]
  out.push([pair(x, y), word(y), Math.imul(x, y)])
}
console.log(JSON.stringify(out))
