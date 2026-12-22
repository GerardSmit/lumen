// Link the same guest object against two vecmath runtime archives.
import { vec3, dot } from 'vecmath'

function verify(ok) {
  if (!ok) throw Error('vector field read changed')
}
const a = vec3(1, 2, 3)
const fixed = {x: 4, y: 5, z: 6}
const erased = {x: 4, filler: 1, y: 5, z: 6}
delete erased.filler
const moved = {z: 6, y: 0, x: 4}
delete moved.y
moved.y = 5
let reads = 0
const property = {z: 6, y: 5, x: 4}
Object.defineProperty(property, 'y', { get() { ++reads; return 5 } })
const inherited = Object.create({z: 6})
inherited.y = 5
inherited.x = 4

function sample(b, count) {
  const start = Date.now()
  let sum = 0
  for (let i = 0; i < count; ++i) sum += dot(a, b)
  const elapsed = Date.now() - start
  verify(sum === count * 32)
  return elapsed
}

for (const b of [fixed, erased, moved, property, inherited]) sample(b, 1500)
reads = 0
const n = 150000
const timings = {
  fixed: sample(fixed, n),
  erased: sample(erased, n),
  moved: sample(moved, n),
  property: sample(property, n),
  inherited: sample(inherited, n)
}
verify(reads === n && moved.y === 5 && fixed.z === 6)
erased.y = 7
verify(dot(a, erased) === 36)
delete erased.x
verify(Number.isNaN(dot(a, erased)))
let side = 0
Object.defineProperty(moved, 'y', { get() { side++; moved.z++; return 7 } })
verify(dot(a, moved) === 39 && side === 1 && moved.z === 7)
console.log(JSON.stringify({n, reads, timings}))
