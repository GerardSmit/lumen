// Compare the labeled lines from a fresh Node process, the JS interpreter
// and each standalone build. An exception in one probe leaves the rest visible.
function probe(name, run) {
  try { console.log(name + " " + JSON.stringify(run())) }
  catch (e) { console.log(name + " threw") }
}

function gather(queue, open, seen, offsets, blocked, limit = Infinity) {
  let tail = 1
  for (let head = 0; head < tail && head < queue.length; head++) {
    const here = queue[head]
    if (seen[here] + 1 >= limit) break
    for (const step of offsets) {
      const next = here + step
      if (open[next] !== blocked && seen[next] < 0) {
        seen[next] = seen[here] + 1
        queue[tail++] = next
      }
    }
  }
  const result = [tail]
  for (let k = 0; k < tail; k++) result.push(queue[k], seen[queue[k]])
  return result
}

probe("integer-gather", function () {
  const q = new Int32Array(new ArrayBuffer(36), 4, 7)
  q[0] = 3
  return gather(q, new Uint8Array([0, 1, 1, 1, 1, 1, 0]),
    new Int32Array([-1, -1, -1, 0, -1, -1, -1]), [1, -1, 2, -2], 0)
})
probe("mixed-gather", function () {
  return gather([2, 0, 0, 0, 0], new Int32Array([1, 1, 1, -1, 1]),
    new Float64Array([-1, -1, 0, -1, -1]), [1, -1, 2, 0.5, NaN, 99], -1, 2)
})

probe("live-typed-iterator", function () {
  const bytes = new ArrayBuffer(16)
  const source = new Int32Array(bytes, 0, 3)
  const alias = new Int32Array(bytes, 4, 3)
  source[0] = 1
  source[1] = 2
  source[2] = 3
  const visited = []
  for (const v of source) {
    visited.push(v)
    if (v === 1) alias[0] = 9
    if (v === 9) alias[1] = 11
  }
  return visited
})
probe("mutating-list", function () {
  const source = [1, , 3]
  const visited = []
  for (const v of source) {
    visited.push(v === undefined ? -1 : v)
    if (v === 1) { source.push(5); source[2] = 4 }
    if (v === 4) source.pop()
  }
  return visited
})
function shift(out, input, length) {
  for (let i = 0; i < length; i++) out[i] = input[i] + 1
}
probe("overlap", function () {
  const bytes = new ArrayBuffer(144)
  const input = new Float64Array(bytes, 0, 17)
  const out = new Float64Array(bytes, 8, 17)
  input[0] = 10
  shift(out, input, 17)
  return [out[0], out[1], out[15], out[16]]
})

function post(value) {
  const old = []
  for (let n = 0; n < 2; n++) old.push(value++)
  return [typeof value, old[0] === 2n, old[1] === 3n, value === 4n, value === 4]
}
probe("post-number", function () { return post(2) })
probe("post-bigint", function () { return post(2n) })
probe("post-coercion", function () {
  let calls = 0
  const start = {valueOf() { calls++; return 2 }}
  return [post(start), calls]
})
probe("post-throw", function () {
  let tail = 0, calls = 0, caught = false
  const target = new Int32Array(2)
  const bad = {valueOf() { calls++; throw 31 }}
  try { for (const v of [3, bad]) target[tail++] = v }
  catch (e) { caught = e === 31 }
  return [tail, calls, caught, target[0], target[1]]
})

probe("integer-zero", function () {
  const a = new Int32Array([-1, 0])
  const out = []
  for (let i = 1; i < a.length; i++) {
    out.push(1 / (-a[i]) === -Infinity, 1 / (a[0] * a[i]) === -Infinity)
  }
  return out
})
probe("integer-remainder", function () {
  const a = new Uint8Array([0])
  let r = 0
  for (const v of a) r = v % a[0]
  return r !== r
})
probe("integer-overflow", function () {
  const a = new Uint32Array([4294967295, 4294967295])
  let product = 0
  for (let i = 1; i < a.length; i++) product = a[0] * a[i]
  return [product > 1e19, product === 4294967295 * 4294967295]
})
probe("conversions", function () {
  const a = new Float64Array([-0, NaN, Infinity, -Infinity, 4294967295, -4294967297, 16777217, 2.5, 3.5])
  const ints = new Int32Array(a.length)
  const small = new Uint8ClampedArray(a.length)
  const floats = new Float32Array(a.length)
  for (let i = 0; i < a.length; i++) {
    ints[i] = a[i]
    small[i] = a[i]
    floats[i] = a[i]
  }
  return [1 / floats[0] === -Infinity, floats[1] !== floats[1], floats[2] === Infinity,
    floats[3] === -Infinity, floats[6], ints[1], ints[2], ints[3], ints[4], ints[5],
    small[2], small[3], small[7], small[8]]
})
probe("invalid-store-coercion", function () {
  const a = new Int32Array([7])
  let calls = 0
  const value = {valueOf() { calls++; return 5 }}
  for (const key of [1, -1, 1.5, NaN, Infinity]) a[key] = value
  return [a[0], calls]
})
