function make(a, next) {
  function inner(x) { return x * a }
  function layer(k) {
    return function evalAt(x) { return inner(x) + k + next(x) }
  }
  return layer
}
const first = make(2, x => x * 3)
const second = make(-5, x => x + 7)
const out = []
for (let i = 0; i < 30; i++) {
  const saved = (i % 3 ? first : second)(i - 4)
  out.push(saved(i))
}
function mutable(a) {
  let fn = x => x + a
  function both() {
    return [x => fn(x), f => { fn = f }]
  }
  const [read, write] = both()
  out.push(read(5))
  write(x => x * a)
  out.push(read(5))
}
mutable(4)
function cyclic(n) {
  function even(x) { return x ? odd(x - 1) : true }
  function odd(x) { return x ? even(x - 1) : false }
  return even(n)
}
out.push(cyclic(5), cyclic(4))
console.log(JSON.stringify(out))
