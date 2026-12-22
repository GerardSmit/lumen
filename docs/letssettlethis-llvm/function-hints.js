// A field, a closure selected at a join, and a forwarded parameter may all
// change their targets between calls. Every prediction needs a live guard.
const log = []
const out = []
function transform(x) { return x * 2 + 1 }
function invert(x) { return 100 - x }
function dynamic() {
  log.push('pick')
  return invert
}
function factory(useFirst, flag) {
  let chosen = useFirst ? transform : dynamic()
  const adjust = function adjust(x) { return flag ? chosen(x) + 10 : chosen(x) - 1 }
  return {
    evalAt: adjust,
    set(f, s) { chosen = f; flag = s }
  }
}
function direct(rec, value) { return rec.evalAt(value) }
function relay(fn, x, flag) {
  if (flag) fn = invert
  return fn(x) + 1
}
function apply(rec, x) {
  try { out.push(direct(rec, x)) } catch (_) { out.push('threw') }
}
const a = factory(true, true)
const b = factory(false, false)
for (let i = 0; i < 20; i++) {
  apply(a, i)
  apply(b, i)
  out.push(relay(transform, i, i % 4 === 3))
}
a.set(invert, '')
apply(a, 4)
a.set(null, 5)
apply(a, 6)
a.set(transform, {})
apply(a, 7)
b.evalAt = function adjust(x) { return 3 * x }
apply(b, 5)
b.evalAt = false
apply(b, 6)
const c = {}
c.evalAt = transform
apply(c, 9)
Object.defineProperty(c, 'evalAt', {
  get() { log.push('read'); return function (x) { return x + 24 } }
})
apply(c, 8)
console.log(JSON.stringify([out, log]))
