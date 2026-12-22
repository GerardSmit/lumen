// A named descriptor must make both fast spellings of a dense slot miss.
const log = []
const a = [3, 5, 7]
function read(xs, i) { return xs[i] }
function put(xs, i, v) { xs[i] = v }
function some(xs, limit) { return xs.some(x => x > limit) }
for (let n = 0; n < 20; n++) {
  put(a, 1, 5)
  read(a, 1)
  some(a, 9)
}
let value = 11
Object.defineProperty(a, 1, {
  get() { log.push('get'); return value },
  set(x) { log.push(x); value = x },
  enumerable: true, configurable: true
})
log.push(1 in a, '1' in a, some(a, 9), read(a, 1), read(a, '1'))
put(a, '1', 17)
put(a, 1, 19)
log.push(read(a, 1), read(a, '1'))
Object.defineProperty(a, '1', { value: 4, writable: true, configurable: true })
log.push(a[1], some(a, 9))
delete a[1]
log.push(a.length, 1 in a, read(a, '1'))
a['01'] = 27
Object.defineProperty(a, 5, {get() { return 31 }, configurable: true})
log.push(a.length, 4 in a, 5 in a, a[5], read(a, '5'))
a.length = 1
a.length = 6
log.push(a.length, 5 in a, a['01'], a[5])
console.log(JSON.stringify(log))
