// Numeric conversion may run the supplied method twice. Replacing the
// global callee cannot replace the function already captured by a call.
let journal = []
let op = multiply
let seen
function multiply(p) {
  journal.push(['enter', typeof p.a, typeof p.b, p.b])
  const result = p.a * p.b
  journal.push(['leave', String(result)])
  return result
}
function replace(p) { seen = p; journal.push('other'); return p.a }
function apply(obj) { return op({a: obj, b: obj + 1}) }
const n = {valueOf() { journal.push('convert'); op = replace; return 5 }}
journal.push('basic', n + 1, n * 6, 6 * n, 8 - n, n / 2, Number(n))
op = multiply
journal.push('result', apply(n), op === replace, typeof seen)
journal.push('after', apply(7), seen.b)
op = multiply
const m = {valueOf() { journal.push('m'); return 3 }}
journal.push('simple', apply(m))
const p = { valueOf() { journal.push('p'); return '05' } }
journal.push('text', p + 1, p * 3)
const l = { valueOf() { journal.push('a'); return 4 } }
const r = { valueOf() { journal.push('b'); return 8 } }
journal.push('pair', l + r, l * r)
console.log(JSON.stringify(journal))
