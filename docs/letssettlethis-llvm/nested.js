// Each layer has the same capture index for a different object or
// number. Vary identities as well as payloads after training the sites.
function chain(value, bias) {
  let scale = { value }
  function leaf(n) { return n * scale.value }
  let fn = leaf
  function middle(n) { return fn(n) + bias }
  function outer(n) { return middle(n) + middle(n + 1) }
  return {
    call: outer,
    scale(k) { scale = k },
    replace(f) { fn = f },
    add(k) { bias = k },
    reset() { fn = leaf }
  }
}

const a = chain(2, 10)
const b = chain(-3, 12)
const result = []
function run(f, count) {
  let sum = 0
  for (let i = 0; i < count; i++) sum += f(i)
  result.push(sum)
}
run(a.call, 70)
run(b.call, 70)
a.add(4)
run(a.call, 51)
let hits = 0
a.scale({get value() { hits++; return hits }})
run(a.call, 6)
result.push(hits)
a.scale({value: 7})
run(a.call, 37)
a.replace(x => { hits++; return x - hits })
run(a.call, 4)
result.push(hits)
a.replace(null)
try { run(a.call, 10) } catch (e) { result.push("caught") }
a.reset()
run(a.call, 63)
run(b.call, 11)
b.scale({x: 1, value: -7})
run(b.call, 99)
console.log(JSON.stringify(result))
