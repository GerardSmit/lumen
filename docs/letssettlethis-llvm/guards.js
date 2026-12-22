// The same caller must survive changes of both the resolved member and the
// captured closure. Every loop below reuses the call site after a warmup.
(() => {
  const trace = [], values = []
  const saved = Math.imul, floor = Math.floor
  function scramble(x, y) {
    const a = Math.imul(x, y)
    return Math.imul(a ^ (a >>> 8), 131) >>> 0
  }
  function rounded(x) { return Math.floor(Math.abs(x)) }
  let f = scramble
  function use(x, y) { return f(x, y) }
  for (let i = 0; i < 21; i++) {
    if (i === 3) Math.imul = (x, y) => { trace.push([i, x, y]); return x - y }
    if (i === 4) Math.imul = saved
    if (i === 6) Math.imul = Math.max
    if (i === 7) Math.imul = saved
    if (i === 8) f = (a, b) => { trace.push(i); return a + b }
    if (i === 9) f = scramble
    if (i === 10) Math.floor = Math.ceil
    if (i === 12) Math.floor = floor
    if (i === 13) delete Math.imul
    if (i === 14) Math.imul = saved
    if (i === 15) Math.imul = () => { trace.push(i); throw 73 }
    if (i === 16) Math.imul = saved
    if (i === 17) f = scramble.bind(null, 37)
    if (i === 18) f = scramble
    try { values.push(use(i - 6, 11)) }
    catch (e) { values.push(e === 73 ? 73 : 'missing') }
    values.push(rounded(i - 4.25))
  }
  console.log(JSON.stringify([values, trace]))
  function threshold(x) { return Number.isInteger(x) && Math.min(x, 3.5) <= 3 }
  const numbers = [0, -0, 3.5, 1, 2, NaN, Infinity, '2', null, false, undefined]
  let out = []
  for (const x of numbers) out.push(threshold(x))
  console.log(JSON.stringify(out))

  // Resolving a method once does not freeze future reads of that property.
  const owner = { repeat(n) { return n <= 0 ? 7 : this.repeat(n - 1) + 1 } }
  function again(n) { return owner.repeat(n) }
  const get = () => { owner.repeat = n => 90 + n; return 2 }
  const before = again(3)
  const changed = owner.repeat(get())
  console.log(JSON.stringify([before, changed, again(2)]))

  let savedMix = function (x) { return Math.floor(x) * 3 }
  const originalMix = savedMix
  function compose(x) { return savedMix(x) + savedMix(x + 2.5) }
  const composed = []
  for (let i = 0; i < 13; i++) {
    if (i === 3) Math.floor = Math.ceil
    if (i === 5) Math.floor = floor
    if (i === 7) savedMix = x => 2 * x
    if (i === 9) savedMix = originalMix
    if (i === 10) savedMix = originalMix.bind(null, -5)
    if (i === 11) savedMix = null
    if (i === 12) savedMix = originalMix
    try { composed.push(compose(i + 0.125)) } catch (e) { composed.push('error') }
  }
  console.log(JSON.stringify(composed))
})()
