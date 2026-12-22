// The same operations have to work on fresh and shared records. Writes
// to one of two aliases have to reach the other on every loop exit.
(() => {
  function build(a, b) { return {low: a, high: b} }
  function keep(r) { return r }
  function turn(a, b, steps) {
    const t = build(a, b)
    for (let i = 0; i < steps; i++) {
      const was = t.low
      t.low = t.high + i
      t.high = was * -1
    }
    return t
  }
  function edit(r) { r.high += 10; return r }
  function combine(a, b, flip) {
    const x = {low: a, high: b}
    const y = flip ? keep(x) : build(a, b)
    x.low = b
    y.high = a
    return [x.low, y.low, x.high, y.high, x === y]
  }
  function both(a) {
    const p = {low: a, high: a + 1}
    const q = keep(p)
    p.low *= 3
    return q.low
  }
  const out = []
  for (let i = 0; i < 17; i++) {
    const r = turn(i, 2 * i, i % 4)
    const s = edit(r)
    out.push([r, r === s, both(i), combine(i, i + 1, i % 2)])
  }
  let ran = 0
  const operand = {valueOf() { ran++; return 3 }}
  out.push(turn(operand, 2, 1), ran, Object.is(turn(0, 3, 1).high, -0))
  console.log(JSON.stringify(out))
})()
