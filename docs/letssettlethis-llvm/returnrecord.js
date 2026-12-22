// Exercise private numeric returns and the ordinary path at the same sites.
(() => {
  function dimensions(a, b, swap) {
    if (swap) return {width: b, height: -a, depth: a * b}
    return {width: a, height: b, depth: a + b}
  }
  let make = dimensions
  const hits = [], output = []
  function read(a, b, swap) {
    const {height, width, depth} = make(a, b, swap)
    return height + width * 10 + depth * 100
  }
  function forward(a, b, swap) {
    const pair = dimensions(a, b, swap)
    return pair.height * 2 - pair.width + pair.depth
  }
  for (let i = 0; i < 32; ++i) {
    output.push(read(i, 2, i % 2 !== 0), forward(i, -1.5, i % 2 === 0))
  }
  const watched = {
    get width() { hits.push(1); return 5 },
    get height() { hits.push(2); return 6 },
    get depth() { hits.push(3); return 7 }
  }
  const exceptional = {get width() { throw 11 }, get height() { hits.push(4); return 9 }}
  for (const f of [() => watched, () => exceptional, () => null, () => ({width: 34}), dimensions]) {
    make = f
    try { output.push(read(5, 6, true)) } catch (e) { output.push(e === 11 ? 11 : 'caught') }
  }
  function escapes(a, b) {
    const r = dimensions(a, b, true)
    const v = r.height
    return [v, r]
  }
  const first = escapes(1, 5), second = escapes(1, 5)
  first[1].height = 123
  output.push(first, second, first[1] === second[1])
  function sign(a, b) {
    const {height} = dimensions(a, b, true)
    return 1 / height === -Infinity
  }
  output.push(sign(0, 4), sign(0, 4), sign(-0, 4), read('9', 7, false))
  console.log(JSON.stringify([output, hits]))
})()
