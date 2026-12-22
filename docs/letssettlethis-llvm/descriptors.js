// Definitions must replace accessors without observing the old value.
const events = []
const proto = {
  set k(v) { events.push(['inherited', v]) },
  get path() { events.push('path'); return 3 }
}
const target = Object.create(proto)
Object.defineProperty(target, 'k', {value: 4, writable: true, configurable: true, enumerable: true})
Object.defineProperty(target, 'path', {value: 9})
const hidden = 'a property longer than seven bytes'
Object.defineProperty(target, hidden, {get() { events.push('old'); return 8 }, configurable: true})
const desc = {
  get enumerable() { events.push('enumerable'); return true },
  get configurable() { events.push('configurable'); return true },
  get value() { events.push('value'); return 23 },
  get writable() { events.push('writable'); return true }
}
Object.defineProperty(target, hidden, desc)
Object.defineProperty(target, 'k', {
  get() { events.push('read'); return 1 },
  set(x) { events.push(['write', x]) },
  configurable: true
})
Object.defineProperty(target, 'k', {set: undefined})
events.push(target.k)
Object.defineProperty(target, 'k', {value: 10, writable: true})
target.k = 11
const view = new Uint8Array(2)
Object.defineProperty(view, '1', {value: 31})
Object.defineProperty(view, '01', {get() { return 12 }, configurable: true, enumerable: true})
Object.defineProperty(view, '01', {value: 17})
let rejected = 0
for (const d of [{get: 42}, {get() {}, value: 1}, {set: null}, {writable: true, set() {}}]) {
  try { Object.defineProperty(target, 'bad', d) } catch (_) { rejected++ }
}
console.log(JSON.stringify([events, target.k, target.path, target[hidden],
  Object.keys(target), {...target}, view[1], view['01'], Object.keys(view), rejected]))
