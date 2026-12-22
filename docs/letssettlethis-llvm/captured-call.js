// The same caller can see a replacement, a throwing target or a new closure.
"use strict"
function apply(value, count) {
  function run(x) {
    let n = 0
    for (let i = 0; i < count; ++i) n += value(x, i)
    return n
  }
  return { run, set(x) { value = x } }
}
function make(k) { return (x, i) => (x - i) * k }
const obj = apply(make(2), 8)
const out = [obj.run(4), obj.run(9)]
obj.set(make(-1.5))
out.push(obj.run(5))
obj.set(function (x, i) { return this === undefined ? i + x : 0 })
out.push(obj.run(8))
obj.set((x, i) => { if (i === 6) throw i; return x })
try { obj.run(10) } catch (x) { out.push(x) }
obj.set(make(7))
out.push(obj.run(3))
console.log(JSON.stringify(out))
