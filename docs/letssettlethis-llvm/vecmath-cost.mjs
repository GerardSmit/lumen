// Standalone native binding benchmark. Link the same object twice, changing
// only the runtime archive. The registered module is examples/console-gc's
// vecmath. Run vecmath.mjs separately for exceptional and replacement cases.
import { vec3, dot, add } from 'vecmath'

function check(test) {
  if (!test) throw Error('native record result differed')
}
const a = vec3(1, 2, 3)
const plain = {x: 4, y: 5, z: 6}
const reversed = {z: 6, y: 5, x: 4}
const inherited = Object.create({z: 6})
inherited.x = 4
inherited.y = 5
let reads = 0
const accessor = {x: 4, get y() { reads++; return 5 }, z: 6}

function gather(b, count) {
  let total = 0
  const start = Date.now()
  for (let i = 0; i < count; i++) total += dot(a, b)
  const ms = Date.now() - start
  check(total === count * 32)
  return ms
}

function produce(b, count) {
  let p = vec3(0, 0, 0)
  const start = Date.now()
  for (let i = 0; i < count; i++) p = add(p, b)
  const ms = Date.now() - start
  check(p !== b && p.x === count * 4 && p.y === count * 5 && p.z === count * 6)
  return ms
}

const n = 150000
for (const b of [plain, reversed, inherited, accessor]) gather(b, 1000)
produce(plain, 1000)
reads = 0
const timings = {
  ordered: gather(plain, n),
  reordered: gather(reversed, n),
  inherited: gather(inherited, n),
  accessor: gather(accessor, n),
  produced: produce(reversed, n)
}
check(reads === n && a.x === 1 && reversed.x === 4 && plain.y === 5)
console.log(JSON.stringify({n, reads, timings}))
