// Alternate growth and shortening, reference ownership, holes and
// replacement callbacks. Push with an explicit undefined still appends.
function add(a, x) { return a.push(x) }
function append(a, x) { a.push(x) }
let a = []
const old = { ok: true }
const checks = []
for (let i = 0; i < 260; i++) {
  if (i % 6 === 1) a.pop()
  const item = i % 4 === 0 ? old : i % 3 === 0 ? undefined : i + 0.25
  const n = add(a, item)
  checks.push([n, a.length, a[n - 1] === item, n - 1 in a])
  append(a, item)
}
old.ok = false
a.length = 5
checks.push(add(a, undefined), a.length, 5 in a)
const other = { push(item) { return this.n += item }, n: 17 }
checks.push(add(other, 26), other.n)
a.push = function(x) { return this.length + x }
checks.push(add(a, 123), a.length)
delete a.push
checks.push(add(a, old), a[a.length - 1] === old)
const frozen = Object.freeze([1, 2, 3])
try { add(frozen, 4) } catch (_) { checks.push('frozen') }
console.log(JSON.stringify([a, checks, frozen]))
