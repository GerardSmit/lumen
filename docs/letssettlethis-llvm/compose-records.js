(() => {
  function mirror(p, d) { return {north: p.east - d, east: p.north + d} }
  function invert(p, d) { return {east: p.east, north: d - p.north} }
  function read(f, n, e, delta) {
    const {north, east} = f({north: n, east: e}, delta)
    return north * 10 + east
  }
  function branch(n, e, alt) {
    const t = {north:n, east:e}
    const {north, east} = alt ? invert(t, 3) : mirror(t, 3)
    return [t.north, t.east, north, east]
  }
  const out = []
  for (let i = 0; i < 20; i++) {
    out.push(read(i % 5 ? mirror : invert, i, 2 * i, i - 3))
    if (i < 3) out.push(branch(i, -i, i % 2))
  }
  let calls = 0
  const effect = {valueOf() { calls++; return 11 }}
  out.push(read(mirror, effect, 2, 1), calls)
  const missing = () => null
  try { read(missing, 1, 2, 3) } catch (_) { out.push("caught") }
  console.log(JSON.stringify(out))
})()
