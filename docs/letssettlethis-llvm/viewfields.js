// Compare the labeled records with Node. No output from one runtime is an
// input to the other. Keep each operation independent of earlier cases.
function show(label, test) {
  try { console.log(label + " " + JSON.stringify(test())) }
  catch (e) { console.log(label + " threw") }
}

show("string-and-symbol-keys", function () {
  const a = new Uint8Array([3, 5])
  const first = Symbol("1"), second = Symbol("1")
  a[first] = 9
  a["02"] = 12
  a[false] = 13
  a[second] = 11
  a["-0"] = 17
  a.extra = 19
  delete a["02"]
  a["02"] = 21
  const symbols = Object.getOwnPropertySymbols(a)
  const copy = Object.assign({}, a)
  const seen = []
  for (const x of a) seen.push(x)
  return [Object.keys(a), Object.values(a), Object.entries(a), Object.getOwnPropertyNames(a),
    symbols.length, symbols[0] === first, symbols[1] === second, copy[first], copy[second],
    copy[0], copy[1], copy["02"], copy.false, seen]
})

show("own-accessor", function () {
  const a = new Int32Array([7, 9])
  let gets = 0, sets = 0, keys = 0
  const name = {toString() { keys++; return "first" }}
  Object.defineProperty(a, name, {
    configurable: true,
    get() { gets++; return this[0] },
    set(v) { sets++; this[0] = v }
  })
  const out = [Object.keys(a), Object.getOwnPropertyNames(a), "first" in a,
    Object.hasOwn(a, "first"), gets, sets, keys, a.first]
  a.first = 18
  out.push(a.first, a[0], gets, sets, delete a.first, "first" in a)
  return out
})

show("enumerable-getter", function () {
  const a = new Uint16Array([41])
  const proto = Uint16Array.prototype
  proto.later = 99
  a["02"] = 3
  a.later = 7
  let gets = 0
  Object.defineProperty(a, "02", {
    get() {
      gets++
      delete this.later
      this.extra = 8
      return this[0] + 1
    }
  })
  const keys = Object.keys(a)
  const prior = gets
  const values = Object.values(a)
  const entries = Object.entries(a)
  const out = [keys, prior, values, entries, gets, a.later]
  delete proto.later
  return out
})

show("numeric-accessors", function () {
  const a = new Uint8Array([3])
  const rejected = []
  let calls = 0
  for (const key of [0, "0", "1", "-0", "1.5", "NaN", "Infinity"]) {
    try { Object.defineProperty(a, key, {get() { calls++; return 99 }}) }
    catch (e) { rejected.push(String(key)) }
  }
  return [rejected, a[0], a[1], calls, Object.keys(a)]
})

show("assign-order", function () {
  const bytes = new ArrayBuffer(4)
  const source = new Uint8Array(bytes, 0, 3)
  const target = new Uint8Array(bytes, 1, 3)
  source[0] = 7
  source[1] = 8
  source[2] = 9
  Object.assign(target, source)
  const overlap = [source[0], target[0], target[1], target[2]]
  source.info = 12
  const receiver = {}
  Object.defineProperty(receiver, "0", {set(v) { source[1] = v + 1; delete source.info }})
  Object.assign(receiver, source)
  return [overlap, receiver[1], receiver[2], Object.hasOwn(receiver, "info")]
})
