const saved = Number
const log = []
function numeric(v) { return Number(v) }
function bool(x) { return Number(x >= 0 && x < 10) }
function replaceEach(v) {
  return Number((Number = x => x ? 39 : 41, v))
}
let sum = 0
for (let i = 0; i !== 80; i++) {
  sum += bool(i % 12) + numeric(i - 40) + numeric(i < 42)
}
log.push(sum, numeric(null), 1 / numeric(-0) < 0, numeric("13"))
log.push(numeric({valueOf() { log.push("convert"); return 17 }}))
try { numeric({valueOf() { throw 12 }}) } catch (e) { log.push(e) }
log.push(replaceEach(true), numeric(false), bool(4))
Number = saved
log.push(numeric(false), bool(4))
for (let i = 0; i < 10; i++) log.push(numeric(i % 2 === 0))
console.log(JSON.stringify(log))
