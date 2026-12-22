// A conversion is a call through its current binding. Even a predicted
// builtin can change while its arguments are being evaluated.
const saved = Number
const log = []
const results = []
let convert = saved
function run(x) { return convert(x) }
function get(x) { convert = n => { log.push(n); return n ? 12 : 13 }; return x }
function order(x) { return convert(get(x)) }
for (let i = 0; i < 32; ++i) results.push(run(i % 2 === 0))
results.push(run(null), run(2.5), 1 / run(-0) === -Infinity, run('92'))
results.push(order(true), run(true), run(false))
convert = saved
results.push(run({ valueOf() { log.push('read'); return 4 }}))
try { run({ valueOf() { log.push('fail'); throw 12 } }) } catch (e) { results.push(e) }
results.push(run(35n), run(true), run(42))
const other = { Number(x) { return x ? 'yes' : 'no' } }
convert = other.Number
results.push(run(true), run(false))
convert = saved
results.push(run(false), run(true))
console.log(JSON.stringify([results, log]))
