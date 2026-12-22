// Generate an independent, large initializer without checking in thousands
// of constants. Run the generated script with Node and through LLVM.
import { writeFileSync } from 'node:fs'

const output = process.argv[2]
if (!output) throw new Error('Provide the path for the generated script')
const data = Array.from({length: 2304}, (_, i) => {
  if (i % 317 === 0) return 'touch(' + i + ')'
  if (i % 233 === 0) return 'flag ? 70 : 71'
  if (i % 107 === 0) return '{y: 5, x: -7}'
  if (i % 89 === 0) return "['nested', {value: 23}]"
  if (i % 67 === 0) return "'long repeated field'"
  if (i % 53 === 0) return '' // an actual sparse array slot
  if (i % 43 === 0) return '-0'
  return String(i * 1709 % 4001)
})
// Long strings keep a counted value in every scratch slot between chunks.
// The two calls and the alternative branches must split runs.
const labels = Array.from({length: 196}, (_, i) => {
  if (i === 40 || i === 153) return 'touch(' + (3000 + i) + ')'
  if (i === 95) return "flag ? 'branch one' : 'branch two'"
  return JSON.stringify('label ' + (100 + i % 23))
})
const layouts = Array.from({length: 144}, (_, i) => '{layout' + i + ': ' + i + '}')
writeFileSync(output, `
const roots = [${layouts.join(',')}]
const events = []
function touch(value) {
  events.push(value)
  return value
}
function make(flag) {
  const cells = [${data.join(',')}]
  const names = [${labels.join(',')}]
  return {cells, names, pair: flag ? {x: 1, y: 2} : {y: 4, x: 3}}
}
const first = make(true), second = make(false)
first.cells[89][1].value = 99
first.cells[107].y = 81
first.pair.x = 7
console.log(JSON.stringify([events, 53 in first.cells, 1 / second.cells[43] === -Infinity,
  first.cells !== second.cells, first, second]))

function sumTo(box) {
  let total = 0
  for (let i = 0; i < box.bound; ++i) total += i
  return [total, typeof box.bound]
}
function reverseBound(bounds) {
  let total = 0
  for (let i = 0; bounds.length > i; i++) total += bounds[i]
  return total
}
let reads = 0
const alternating = {get bound() { ++reads; return reads > 3 ? '3' : 4 }}
console.log(JSON.stringify([sumTo({bound: 4.5}), sumTo({bound: '5'}), sumTo({bound: -1}),
  sumTo({bound: NaN}), sumTo(alternating), reads, reverseBound([1, 5, 6, 8])]))

function projection(record) {
  const axis = record.x
  record = null
  return axis
}
const shared = {value: 4}
const inherited = Object.create({x: shared})
let getterCount = 0
const derived = Object.create({get x() { ++getterCount; return this.y }})
derived.y = shared
const plain = projection({x: shared, y: 7})
plain.value++
console.log(JSON.stringify([plain === shared, projection(inherited) === shared,
  projection(derived) === plain, projection({x: {value: 6}}).value, getterCount, shared.value]))

function promoted(values, index) {
  index = values[index]
  for (let n = 0; n < 3; n++) index *= 2
  return index
}
console.log(JSON.stringify([promoted(new Int32Array([3, -9]), 1),
  promoted(['5'], 0), promoted([1.25], 0)]))

const keys = new Map(), seen = new Set()
const indices = new Int32Array([0, -7, 42, 8681])
for (const n of [-0, -7, 42, 8681]) keys.set(n, 'number')
keys.set('42', 'text')
const found = []
for (let i = 0; i < indices.length; i++) {
  const key = indices[i]
  found.push(keys.get(key))
  keys.set(key, 'updated')
  seen.add(key)
}
console.log(JSON.stringify([found, keys.size, keys.get('42'), keys.get(42), keys.get(-0),
  seen.has(-7), seen.has(8681), keys.delete(8681), keys.has(indices[3])]))

function* resume(n) {
  try {
    yield n
    yield n + 1
    yield n + 2
  } catch (e) {
    yield e
  } finally {
    events.push('closed')
  }
  return n + 3
}
const a = resume(6), b = resume(0)
console.log(JSON.stringify([a.next(), a.next(), a.next(), a.next(), b.next(),
  b.throw('handled'), b.next(), events[events.length - 1]]))

function readIndex(items, key) { return items[key] }
function replace(items, key, value) { items[key] = value; return items[key] }
const tag = {value: 23}, words = [null, tag, undefined, , 'longer than seven']
const indicesToRead = [-0, 0, 1, 2, 3, 4, 5, 0.25, NaN, Infinity, '1', '04', 5e-324]
const gathered = []
for (const index of indicesToRead) gathered.push(readIndex(words, index))
for (const i of new Int32Array([1, 2, 0])) gathered.push(readIndex(words, i))
const indexedAlias = readIndex(words, 1)
replace(words, 1, {value: 100})
console.log(JSON.stringify([gathered, indexedAlias === tag, indexedAlias.value, words[1].value,
  replace(words, 3, true), 3 in words, roots[143].layout143]))
let object = {bucket: [{nested: {result: tag}}]}
object = object.bucket
object = object[0]
object = object.nested
object = object.result
let captured = object
const readCaptured = () => captured
const copy = readCaptured()
captured = null
const sequence = [null, , 'abcdefgh', tag]
const yielded = []
for (const value of sequence) {
  yielded.push(value)
  if (yielded.length === 2) sequence[2] = 'updated item'
}
console.log(JSON.stringify([object === tag, copy === object, readCaptured(), yielded,
  yielded[1] === undefined, yielded[3] === tag]))
function isKind(box, name) {
  return [box.kind === 'bridge', box.kind === 'mountain', box.kind !== 'bridge', box.kind === name]
}
for (const kind of [undefined, null, '', 'bridg', 'bridge', 'bridge!', 'mountain',
                    'moun' + 'tain', 'mountains', 0, false, {toString() { return 'bridge' }}])
  console.log(JSON.stringify(isKind({kind}, 'bridge')))
function within(v, n) {
  return [v === n, n === v, v < n, n < v, v >= n, n >= v, v !== n, n !== v]
}
const signed = new Int32Array([-2147483648, -1, 0, 5, 2147483647])
function mixed(data, i) {
  const value = data[i]
  return [value === 0, 0 === value, value < 0.5, 0.5 < value, value <= 5, 5 >= value]
}
for (let i = 0; i < signed.length; ++i) {
  console.log(JSON.stringify([mixed(signed, i), within(signed[i], -0), within(signed[i], 5.25)]))
}
`)
