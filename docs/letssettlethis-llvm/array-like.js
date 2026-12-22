// A read of length, each getter and each conversion are observable.
// Iterables use their iterator. Ordinary records use the original bound.
const log = []
function input() {
  const x = Object.create({3: 17})
  Object.defineProperty(x, "length", {get() { log.push("length"); return 4.8 }})
  Object.defineProperty(x, "0", {get() { log.push("first"); return 5 }})
  x[1] = 9
  return x
}
const x = input()
const mapped = Uint8Array.from(x, function (v, i) {
  log.push([i, v, this.inc])
  if (i === 0) x[1] = 31
  return {valueOf() { log.push("convert"); if (i === 1) x[2] = 41; return v + 257 }}
}, {inc: 3})
const y = input()
const list = Array.from(y, function (v, i) {
  if (!i) y[1] = 66
  return [this.n, v]
}, {n: 7})
const z = new Uint16Array(input())
const set = new Uint8Array(7)
set.set(input(), 2)
const empty = Uint8Array.from({length: -1})
const typed = Float32Array.from({length: 257}, (_, i) => (i - 7) * 0.125)
const mut = [2, 4, 6]
const copy = Uint8Array.from(mut, (v, i) => { if (!i) mut[1] = 18; return v })
const live = Array.from(mut, (v, i) => { if (!i) mut[1] = 20; return v })
const user = {length: 6, [Symbol.iterator]() { let i = 0; return {
  next() { return i === 3 ? {done:true} : {value:++i, done:false} }
} }}
const made = Uint8Array.from(user)
let invalid = 0
try { Array.from({length: 0}, 42) } catch (e) { invalid++ }
try { Uint8Array.from({length: 0}, 42) } catch (e) { invalid++ }
console.log(JSON.stringify([log, Array.from(mapped), list, Array.from(z), Array.from(set), empty.length,
  typed.length, typed[0], typed[256], Array.from(copy), live, Array.from(made), invalid]))
