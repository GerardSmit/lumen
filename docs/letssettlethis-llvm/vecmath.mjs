// Uses the registered lumen-bind module in examples/console-gc/src/vecmath.rs.
import { vec3, add, sub, dot, cross, length, normalize, scale } from 'vecmath'

function check(test, name) {
  if (!test) throw new Error(name)
}
function equal(p, x, y, z) {
  return p.x === x && p.y === y && p.z === z
}
function translate(op, a, b) {
  return op(a, b)
}
const v = vec3(1, 2, 3)
const plain = {x: 4, y: 5, z: 6}
const reversed = {z: 6, y: 5, x: 4}
const extra = {y: 5, unused: 9, z: 6, x: 4}
const inherited = Object.create({z: 6})
inherited.x = 4
inherited.y = 5
for (const other of [plain, reversed, extra, inherited, plain]) {
  const result = translate(add, v, other)
  check(equal(result, 5, 7, 9), 'ordered read')
  check(equal(sub(result, other), 1, 2, 3), 'record round trip')
  result.y = 10
  check(result !== v && result !== other && v.y === 2 && other.y === 5, 'alias')
}
let reads = 0
const accessor = {x: 4, get y() { reads++; return 5 }, z: 6}
check(dot(v, accessor) === 32 && reads === 1, 'getter')
check(equal(cross(v, plain), -3, 6, -3), 'cross product')
check(length(vec3(0, 3, 4)) === 5, 'length')
check(equal(normalize(vec3(0, 0, 0)), 0, 0, 0), 'zero')
check(equal(scale(v, -2), -2, -4, -6), 'scale')
// A missing field declines the fast path. JS converts undefined to NaN.
const partial = add(v, {x: 1, y: 2})
check(partial.x === 2 && partial.y === 4 && partial.z !== partial.z, 'absent field conversion')
const supplied = add(v, {x: '4', y: null, z: true})
check(equal(supplied, 5, 2, 4), 'numeric conversion')
let threw = false, effects = ''
const failure = {
  get x() { effects += 'x'; return 1 },
  get y() { effects += 'y'; throw new Error('raised y') },
  get z() { effects += 'z'; return 3 },
}
try { add(v, failure) } catch (e) { threw = e.message === 'raised y' }
check(threw && effects === 'xy', 'getter exception and order')
const local = {add(a, b) { return {x: a.x - b.x, y: 0, z: 42} }}
check(equal(translate(local.add, v, plain), -3, 0, 42), 'call identity')
let p = vec3(0, 0, 0)
for (let i = 0; i < 128; i++) p = translate(add, p, i % 2 ? reversed : plain)
check(equal(p, 512, 640, 768), 'loop')
console.log(JSON.stringify([p.x, p.y, p.z, reads, threw]))
