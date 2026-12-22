// A library method, callback and nested closure can all be replaced.
// none of these lookups may be skipped on an identity guard failure.
const log = []
const out = []
const samples = [1, 5, 6, 8]
function make(delta) {
  function scale(x) { return Math.abs(x - delta) }
  let read = scale
  return {
    visit(xs, base) { return xs.some(x => Math.abs(x + base) <= 5 && read(x) <= 2) },
    replace(fn) { read = fn },
    restore() { read = scale }
  }
}
const a = make(4)
const b = make(-5)
for (let i = 0; i < 16; ++i) out.push([a.visit(samples, i % 4 - 1), b.visit(samples, i % 3)])
a.replace(x => { log.push(["f", x]); return 0 })
out.push(a.visit(samples, 0))
a.restore()
out.push(a.visit(samples, -1))
const abs = Math.abs
Math.abs = function (x) { log.push(["a", x]); return abs(x) + 2 }
out.push(a.visit(samples, -2))
Math.abs = abs
out.push(a.visit(samples, -1))
const alternate = [1, 8]
alternate.some = function (fn) { log.push('method'); return !fn(this[1]) }
out.push(a.visit(alternate, 3))
a.replace(x => { log.push(["throw", x]); throw 19 })
try { a.visit(samples, 0) } catch (e) { out.push(e) }
a.restore()
out.push(a.visit(new Int8Array(samples), 0))
console.log(JSON.stringify([out, log]))
