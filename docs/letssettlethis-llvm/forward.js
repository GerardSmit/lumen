// The callees use different argument order and read captures in reverse.
// Both the closure and the unboxed inputs must still be current at entry.
(() => {
  let gain = 3, bias = 12
  function read(view, at) { return bias + view[at] * gain }
  let pick = read
  function pair(at, view) { return pick(view, at) + pick(view, at + 1) }
  const span = new Int32Array(new ArrayBuffer(24), 4, 4)
  span.set([5, -17, 0, 9])
  const out = [], log = []
  function apply(i, values) {
    try { out.push(pair(i, values)) } catch (e) { out.push('threw') }
  }
  for (let k = 0; k < 10; k++) apply(k % 3, span)
  gain = -1
  apply(1, span)
  bias = 'n'
  apply(2, span)
  bias = 4
  apply(2, span)
  for (const k of [3, -1, 1.25, NaN, -0, Infinity, '0', 0]) apply(k, span)
  apply(0, {get 0() { gain = 7; log.push(1); return 5 }, get 1() { log.push(2); return 9 }})
  apply(1, new Float64Array([2, -0.5, 0.125]))
  apply(0, [1, 2])
  apply(0, span)
  const alternate = {p: (view, n) => { log.push(n); return view[n] - n }}
  pick = alternate.p
  apply(1, span)
  pick = read
  apply(1, span)
  pick = null
  apply(1, span)
  pick = read
  gain = {valueOf() { log.push(8); return 5 }}
  apply(1, span)
  gain = 2
  apply(1, span)
  console.log(JSON.stringify([out, log]))
})()
