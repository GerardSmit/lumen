// Compare the labeled output in independent processes. Each block isolates
// a specific rule so one unsupported feature cannot hide the other results.
function show(label, test) {
  try { console.log(label + " " + JSON.stringify(test())) }
  catch (e) { console.log(label + " threw") }
}

show("number-and-text", function () {
  const a = new Uint16Array([3, 5, 7])
  const keys = [0, -0, "0", "1", "2", "02", false, "false", 1.5, "1.5",
    NaN, "NaN", "Infinity", -1, "-0", "1e+21", "1e21", "9007199254740993"]
  const out = []
  for (let n = 0; n < keys.length; n++) {
    const key = keys[n]
    const before = a[key]
    a[key] = 100 + n
    out.push([before, a[key], key in a, Object.hasOwn(a, key)])
  }
  return out
})

show("per-view-properties", function () {
  const bytes = new ArrayBuffer(16)
  const a = new Int32Array(bytes, 4, 2)
  const b = new Int32Array(bytes, 4, 2)
  a[0] = 42
  const child = {id: 3}
  const sym = Symbol("0")
  a[sym] = child
  a[false] = 8
  a["02"] = 9
  a.extra = child
  const out = [a[sym] === child, a[0], b[0], a.false, b.false, a["02"], b["02"],
    a.extra === child, "extra" in a, delete a.extra, "extra" in a, delete a.extra, delete a["-0"]]
  return out
})

show("prototype", function () {
  const a = new Uint8Array([5])
  const p = Uint8Array.prototype
  p["-0"] = 21
  p["2"] = 22
  p["1.5"] = 23
  p["02"] = 24
  const out = [a["-0"], a[2], a[1.5], a["02"], "1.5" in a, "02" in a]
  a["02"] = 9
  out.push(a["02"], delete a["02"], a["02"])
  delete p["-0"]
  delete p["2"]
  delete p["1.5"]
  delete p["02"]
  return out
})

show("inherited-accessor", function () {
  const a = new Uint16Array([5])
  const b = new Uint16Array([7])
  const p = Uint16Array.prototype
  let gets = 0, sets = 0
  Object.defineProperty(p, "first", {
    configurable: true,
    get() { gets++; return this[0] },
    set(v) { sets++; this[0] = v }
  })
  const before = a.first
  a.first = 21
  const out = [before, a.first, b.first, gets, sets, Object.hasOwn(a, "first")]
  delete p.first
  return out
})

show("coercion-order", function () {
  const a = new Int32Array([3, 7])
  const log = []
  const value = {valueOf() { log.push("value"); return 17 }}
  const key = {toString() { log.push("key"); return "1" }}
  a[key] = value
  for (const k of ["-0", "NaN", 1.5, -1, 2, Infinity]) a[k] = value
  a["02"] = value
  let caught = false
  try { a[9] = {valueOf() { log.push("throw"); throw 29 }} }
  catch (e) { caught = e === 29 }
  return [a[0], a[1], a["02"] === value, log, caught]
})

show("primitive-domains", function () {
  const n = new Int32Array([1])
  const b = new BigInt64Array(1)
  let caught = 0
  try { n[9] = 1n } catch (e) { caught++ }
  try { n[-1] = Symbol("7") } catch (e) { caught++ }
  try { b["NaN"] = 8 } catch (e) { caught++ }
  b[0] = true
  const first = b[0] === 1n
  b[0] = "-3"
  return [caught, first, b[0] === -3n, n[0]]
})

show("object-bigint", function () {
  const b = new BigInt64Array(2)
  let calls = 0, strings = 0, caught = 0
  const exact = {valueOf() { calls++; return 9007199254740993n }}
  b[0] = exact
  b[8] = exact
  b[1] = {valueOf() { calls++; return this }, toString() { strings++; return "-3" }}
  try { b[NaN] = {valueOf() { calls++; throw 31 }} }
  catch (e) { if (e === 31) caught++ }
  try { b["-0"] = {valueOf() { calls++; return 7 }} }
  catch (e) { caught++ }
  return [b[0] === 9007199254740993n, b[1] === -3n, calls, strings, caught]
})
