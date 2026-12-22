// The primitive hook precedes ordinary valueOf and chooses a hint per
// operator. A failure in the first conversion must suppress the second.
const order = []
function operand(label, n) {
  return {
    valueOf() { order.push("wrong"); return 0 },
    [Symbol.toPrimitive](hint) { order.push(label + hint); return n }
  }
}
const a = operand("a", 3)
const b = operand("b", 7)
const c = operand("c", "07")
const bad = { [Symbol.toPrimitive]() { order.push("bad"); return {} } }
const result = [a + b, a - b, a * b, a + c, c + b, a / b]
try { result.push(bad + a) } catch (_) { result.push("caught") }
const fallback = {
  valueOf() { order.push("value"); return this },
  toString() { order.push("text"); return "5" }
}
result.push(fallback + a, fallback * 2)
console.log(JSON.stringify([result, order]))
