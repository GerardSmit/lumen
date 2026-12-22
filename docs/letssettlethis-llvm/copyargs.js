// Test reordered and repeated argument slots, getter order, a receiver,
// and changing a callee while evaluating one of its arguments.
const out = []
const log = []
function pair(a, b) { return a * 100 + b }
function chain(a, b) {
  const x = pair(b, a)
  return [x, pair(a, a), pair(x, b), pair(pair(a, b), x), a, b]
}
for (let i = 0; i < 80; i++) out.push(chain(i / 2, -i))
const o = {
  offset: 3,
  add(a, b) { return a * b + this.offset },
  get one() { log.push(1); return 14 },
  get two() { log.push(2); return 5 }
}
function add(a, b) { return o.add(a, b) }
for (let i = 0; i < 50; i++) out.push(add(i, -1))
out.push(o.add(o.two, o.one))
const original = o.add
function switcher() { o.add = (a, b) => a - b; return 2 }
out.push(o.add(switcher(), o.one), add(2, 14))
o.add = original
out.push(add(5, 6), pair(o.two, o.one))
try { add({valueOf() { log.push("throw"); throw 42 }}, 2) }
catch (e) { out.push(e) }
out.push(add(2, 3))
console.log(JSON.stringify([out, log]))
