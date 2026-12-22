// A fresh arrow passed to a method can be kept and called later when the
// method is replaced. A miss in the middle must visit each getter once.
const out = []
const log = []
let kept
const ys = [1, 5, 9]
function search(xs, a, b) { return xs.some(x => Math.abs(x - a) <= b) }
function locate(xs, a) { return xs.find(x => x > a) }
function total(xs, a, seed) { return xs.reduce((sum, x) => sum + x * a, seed) }
function scan(xs) {
  let n = 0
  for (let i = 0; i < 21; i++) {
    if (xs.every(x => x < i)) ++n
    out.push([search(xs, i, 1), locate(xs, i), total(xs, i, -i)])
  }
  return n
}
out.push(scan(ys), scan(new Uint8Array(ys)))
const changed = [2, 4]
changed.some = function (fn) { kept = fn; return fn(2) }
out.push(search(changed, 4, 1), kept(7), kept(3))
const edge = [1, 2, 3]
Object.defineProperty(edge, 1, {get() { log.push('read'); return 7 }})
out.push(search(edge, 7, 0), locate(edge, 6), total(edge, 3, 10))
const fail = [1, { valueOf() { log.push('throw'); throw 11 } }]
try { search(fail, 6, 1) } catch (e) { out.push(e) }
out.push(search(ys, 5, 0), total([], 1, 0))
console.log(JSON.stringify([out, log]))
