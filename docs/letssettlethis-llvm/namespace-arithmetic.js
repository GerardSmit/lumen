const log = []
let scale = 2
function mix(x, y) { return Math.min(1, (1 - x * x - y * y) * scale) }
function calculate(x) { return Math.floor((x + 0.125) * scale) }
for (let i = 0; i < 80; i++) log.push(mix(i / 16, -i / 8), calculate(i / 4))
log.push(mix({ valueOf() { log.push("value"); return 0.5 } }, 1))
const min = Math.min
Math.min = (x, y) => x + y
log.push(mix(0, 0))
Object.defineProperty(Math, "min", {configurable: true, get() {
  log.push("get")
  scale++
  return min
}})
log.push(mix(1, 1), mix(-1, 1))
try { mix({valueOf() { throw 7 }}, 0) } catch(e) { log.push(e) }
Object.defineProperty(Math, "min", {configurable: true, writable: true, value: min})
log.push(mix(1, 1), calculate(3))
console.log(JSON.stringify(log))
