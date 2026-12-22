// A closure reading two scalar fields and a mutable captured scale.
// Only ordinary present slots may be read before the body is entered.
(() => {
  let scale = 17
  function encode(p) { return p.right * scale + p.left + p.right }
  function consume(p) { return encode(p) }
  function reverse(p) { return p.left - p.right }
  const visits = [], out = []
  const a = {left: 3, right: 4}, b = {right: 6, left: 5}
  const nested = {left: 7, right: 8, flag: true}
  const watched = {
    get right() { visits.push('R'); scale += 1; return 12 },
    get left() { visits.push('L'); return 3 },
  }
  const missing = {left: 1}
  const inherited = Object.create({left: 14, right: 15})
  const throwing = {get right() { visits.push('!'); throw 42 }, left: 0}
  for (const p of [a, a, b, nested, a, watched, a, missing, inherited, throwing, a]) {
    try { out.push(consume(p)) } catch (e) { out.push(e) }
  }
  scale = '2'
  out.push(consume(a))
  scale = -1
  a.right = '9'
  out.push(consume(a))
  a.right = 4
  out.push(consume(a))
  delete a.right
  out.push(consume(a))
  a.right = 10
  out.push(consume(a), reverse(a))
  function readBoth(p, q) { return p.left * q.right - p.right * q.left }
  for (const p of [a, b, a, nested, a]) out.push(readBoth(p, a))
  console.log(JSON.stringify([out, visits]))
})()
