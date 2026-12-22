// The same sites see dense, packed, sparse and overridden receivers.
// A callback guard can fail after inspecting part of a list.
const log = []
const results = []
function run(xs, threshold) {
  const predicate = x => x > threshold
  return [xs.find(predicate), xs.findLast(predicate), xs.some(predicate),
    xs.every(x => x >= threshold), xs.reduceRight((s, x) => s * 10 + x, 0)]
}
for (const xs of [[1, 2, 3, 5], [], new Uint8Array([0, 3, 1, 4]), [9], [0, 1]]) {
  for (const n of [2, 6, 0]) results.push(run(xs, n))
}
results.push(run([1, , 2, 5], 3))
results.push(run([1, 2, {valueOf() { log.push('coerce'); return 4 }}], 2))
const custom = [2, 8]
custom.find = p => { log.push('custom'); return p(4) ? -1 : -2 }
results.push(run(custom, 1))
function lookup(xs, values) {
  return [xs.find(i => values[i]?.kind === 'active'),
    xs.every(i => !values[i]), xs.some(i => values[i]?.kind === 'idle')]
}
const ys = [{kind: 'idle'}, {kind: 'active'}, undefined]
for (let i = 0; i < 10; ++i) results.push(lookup([2, 1, 0], ys))
const getters = {get 1() { log.push('one'); return {kind: 'active'} }}
results.push(lookup([2, 1, 0], getters))
const zeros = [0, -0, -3]
results.push(Object.is(zeros.findLast(x => x === 0), -0))
results.push([1, 2].find(x => x > 4) === undefined)
results.push([1, 2].find((x, ...rest) => rest[0] === 1))
console.log(JSON.stringify([results, log]))
