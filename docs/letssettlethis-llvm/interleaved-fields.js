let delta = 1.25
const seen = []
const out = []
function pair(a, b) { return {small: a * 2, big: b - 3} }
function read(a, b) {
  const p = pair(a, b)
  const left = p.small + delta
  const right = p.big - delta
  return [left, right]
}
for (let i = 0; i < 15; ++i) out.push(read(i, -i))
delta = {valueOf() { seen.push('changed'); delta = 10; return 6 }}
out.push(read(9, 3))
delta = '!'
out.push(read(12, 9))
delta = {valueOf() { seen.push('failed'); throw 4 }}
try { read(1, 2) } catch (e) { seen.push(e) }
delta = -0
out.push(read(-0, 2))
console.log(JSON.stringify([out, seen]))
