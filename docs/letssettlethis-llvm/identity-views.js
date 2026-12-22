// A read-only specialization can borrow a typed view from a live map.
// The miss, initialization and all user-defined methods stay observable.
(() => {
  const values = new WeakMap()
  let made = 0
  function cached(key) {
    let v = values.get(key)
    if (!v) {
      made++
      v = new Uint8Array([made, 9, 0])
      values.set(key, v)
    }
    return v
  }
  function at(key, i) { return cached(key)[i] + 1 }
  function twice(map, k, i) {
    const a = map.get(k)
    if (!a) return -1
    return a[i] * 2
  }
  function mirror(a, b) { return {x:a, y:b} }
  function composed(key, p) {
    const grid = cached(key)
    const q = mirror(p.x + grid[0], p.y - grid[1])
    for (let i = 0; i < 3; i++) q.y += q.x
    return q
  }
  const a = {}, b = {}
  const log = []
  for (let i = 0; i < 24; ++i) {
    const k = i % 2 ? a : b
    log.push(at(k, i % 3))
    const {x, y} = composed(k, {x: i, y: -i})
    log.push(x, y)
    if (i === 6) values.set(a, new Float32Array([3.5, 6, 9]))
    if (i === 13) values.delete(b)
    if (i === 18) values.set(b, [7, 1, 4])
  }
  const map = new Map()
  map.set(a, new Int16Array([5, -12]))
  for (let i = 0; i < 10; i++) log.push(twice(map, a, i % 2))
  map.set(a, new Uint8Array(0))
  log.push(String(twice(map, a, 0)), twice(map, b, 0))
  let calls = 0
  const holder = {
    get get() {
      calls++
      return function(k) { calls++; return k === a ? [8, 2] : [1, 2] }
    }
  }
  log.push(twice(holder, b, 0), calls, made)
  map.get = function() { calls++; return new Uint8Array([31]) }
  log.push(twice(map, a, 0), calls)
  console.log(JSON.stringify(log))
})()
