// A caller that stores the result still needs a fresh identity. The
// order of property creation must follow the original literal.
(() => {
  function pair(a, b) { return {north: a + 1, east: b * 2} }
  function swap(a, b) { return {north: b, east: a} }
  function toObject(a, b) {
    return {lo: a, mid: b, hi: a + b, count: a - b, mass: a * b, temp: a / b}
  }
  function read(o) { return [Object.keys(o), o.north, o.east] }
  const retained = []
  const out = []
  for (let i = 0; i < 30; i++) {
    // Change the callee and the shapes of the values reaching it.
    const build = i % 7 === 0 ? swap : pair
    const a = build(i, i + 2)
    const b = pair(i, i + 2)
    a.north += i
    retained.push(a, b)
    if (i % 5 === 0) out.push([read(a), read(b), a === b])
    if (i < 3) out.push(toObject(i, i + 1))
  }
  const key = retained[2]
  key.marker = true
  const map = new Map()
  for (let i = 0; i < retained.length; i++) map.set(retained[i], i)
  out.push(map.size, map.get(key), retained[3].marker === undefined)
  let calls = 0
  const arg = {valueOf() { calls++; return 41 }}
  out.push(read(pair(arg, -0)), calls, Object.is(pair(1, -0).east, -0))
  function long(a) { return {aVeryLongProperty: a, n: a + 1} }
  function mixed(a) { return a > 0 ? {x: 1, y: a} : {y: a, x: 1} }
  out.push(long(4), mixed(2), mixed(-3))
  console.log(JSON.stringify(out))
})()
