// Numeric extrema have multiple arguments, mutable methods and ordered coercions.
(() => {
  const events = [], out = []
  function extrema(a, b, c, d) { return Math.min(a, b, c, d) + Math.max(a, b, c, d) }
  function inspect(a, b, c) {
    const low = Math.min(a, b, c)
    const high = Math.max(a, b, c)
    return [low, high, 1 / low < 0, 1 / high < 0, low !== low, high !== high]
  }
  for (let i = 0; i < 12; i++) out.push(extrema(i, -1, -2, 8))
  for (const x of [3, -0, NaN, -Infinity, '2', null, undefined]) out.push(inspect(0, x, 0))
  const a = {valueOf() { events.push('a'); return 3 }}
  const b = {valueOf() { events.push('b'); return 6 }}
  const c = {valueOf() { events.push('c'); throw 'stop' }}
  out.push(extrema(a, b, 0, -1))
  try { out.push(extrema(a, c, b, -1)) } catch (e) { out.push(e) }
  const orig = Math.max
  Math.max = function(a, b, c, d) { return a + b + c + d }
  out.push(extrema(3, 5, 9, -4))
  Math.max = orig
  out.push(extrema(3, 5, 9, -4), 1 / Math.min(-0) < 0, Math.max(-1), Math.min(7, 6, 5, 4, 3, 2, 1, 0))
  console.log(JSON.stringify([events, out]))
})()
