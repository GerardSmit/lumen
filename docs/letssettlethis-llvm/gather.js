// Independent numeric cursor probes. Compare each line with Node.
// Repeated keys and non-idempotent updates make a replay observable.
function record(label, run) {
  try {
    console.log(label + " " + JSON.stringify(run()))
  } catch (e) {
    console.log(label + " threw")
  }
}

function snapshot(a) {
  const values = []
  for (let i = 0; i < a.length; i++) values.push(a[i])
  return values
}

function writer(log) {
  return function adjust(keys, prices, floor, start) {
    let used = start
    for (const key of keys) {
      const current = prices[key]
      if (current >= floor) {
        prices[key] = current * 2 + 1
        log[used++] = key
      }
    }
    return used
  }
}

function trace(keys, capacity, start) {
  const prices = new Int32Array([1, 2, -3, 5, 2147483647])
  const log = new Int32Array(capacity).fill(-1)
  const used = writer(log)(keys, prices, 0, start)
  return [used, snapshot(prices), snapshot(log)]
}

record("skip-and-repeat", () => trace([0, 2, 1, 0, 4, 4, 3], 8, 1))
record("typed-source", () => trace(new Uint16Array([3, 2, 3, 0, 1]), 6, 0))
record("empty", () => trace([], 3, 0))
record("short-second-target", () => trace([1, 0, 1, 1], 2, 0))
record("hole-after-progress", () => trace([3, 1, , 0, 1], 5, 0))
record("text-after-progress", () => trace([1, 1, "0", 3], 5, 0))
record("exceptional-keys", () => trace([-0, 0.25, NaN, -1, Infinity, 1], 6, 0))
record("postfix-coercion", () => trace([1, 0], 5, "1"))

record("shared-backing", () => {
  const bytes = new ArrayBuffer(24)
  const prices = new Int32Array(bytes, 0, 5)
  const log = new Int32Array(bytes, 4, 5)
  prices.fill(2)
  const used = writer(log)([1, 2, 2, 3], prices, 0, 0)
  return [used, snapshot(new Int32Array(bytes))]
})

record("source-alias", () => {
  const keys = new Int32Array([1, 2, 3, 0])
  const prices = new Int32Array([2, 3, 4, 5])
  const used = writer(keys)(keys, prices, 0, 1)
  return [used, snapshot(prices), snapshot(keys)]
})

record("write-kinds", () => {
  const prices = new Float64Array([2.25, 3.125])
  const log = new Int16Array(3)
  const used = writer(log)([0, 1, 1], prices, 0, 0)
  return [used, snapshot(prices), snapshot(log)]
})

function total(keys, weights) {
  let sum = 0
  for (const key of keys) sum += weights[key] * 0.5
  return sum
}

record("spill-and-convert", () => {
  let calls = 0
  const key = {toString() { calls++; return "1" }}
  const weights = new Float64Array([1.5, 3, 7])
  const sum = total([0, 2, key, 0], weights)
  return [sum, calls]
})

record("iterator-close", () => {
  const events = []
  const fail = {toString() { events.push("key"); throw 29 }}
  const keys = [0, 1, 2]
  keys[Symbol.iterator] = function () {
    let n = 0
    return {
      next() {
        events.push("next")
        n++
        return {value: n === 1 ? 2 : fail, done: n > 2}
      },
      return() { events.push("close"); return {done: true} }
    }
  }
  let caught = false
  try { total(keys, new Float64Array([1, 2, 3])) }
  catch (e) { caught = e === 29 }
  return [caught, events]
})

record("callback-mutation", () => {
  const keys = [1, 2]
  const weights = new Float64Array([2, 4, 6])
  function append() {
    if (keys.length === 2) {
      keys.push(0)
      weights[2] = 9
    }
  }
  let sum = 0
  for (const key of keys) {
    sum += weights[key]
    append()
  }
  return [sum, keys]
})

record("postfix-width", () => {
  const log = new Int32Array(4)
  const prices = new Int32Array([3, 4])
  const used = writer(log)([1, 0], prices, 0, 1n)
  return [typeof used, used === 3n, snapshot(prices), snapshot(log)]
})
