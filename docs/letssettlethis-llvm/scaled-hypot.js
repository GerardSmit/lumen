// Fractional diagonals can differ by one rounding step. Observe them
// before and after using the result as a movement divisor.
function distance(x, y) { return Math.hypot(x, y) }
function advance(x, y, limit, step) {
  const out = []
  for (let i = 0; i < 12; ++i) {
    const dx = limit - x, dy = limit - y
    const n = distance(dx, dy)
    x += dx * step / n
    y += dy * step / n
    out.push([x, y])
  }
  return out
}
const log = []
const out = [distance(-0.7, 0.7), distance(-9, 10), distance(1e-300, -1e-300),
  distance(1e300, 1e300), Math.hypot(3, -4, 12), Math.hypot(1, 2, 3, 5),
  advance(0.3, 0.3, 1, 0.037), advance(11.25, 9.125, 22.75, 0.63)]
const f = Math.hypot
Math.hypot = function (x, y) { log.push([x, y]); return x - y }
out.push(distance(3, -4))
Math.hypot = f
out.push(distance(-0.7, 0.7), Object.is(distance(-0, -0), 0), Number.isNaN(distance(NaN, 0)),
  distance(Infinity, NaN) === Infinity, Math.hypot() === 0)
console.log(JSON.stringify([out, log]))
