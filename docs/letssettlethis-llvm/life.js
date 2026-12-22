// Compare the complete output of this script under Node and standalone AOT.
// Alternate object, text, scalar and undefined results on a reused call path.
function record(label, run) {
  console.log(label + " " + JSON.stringify(run()))
}

function pick(holder, mode) {
  let answer = holder.left
  if (mode === 0) return answer
  if (mode === 1) return holder.right
  if (mode === 2) answer = undefined
  else if (mode === 3) answer = holder.label
  else if (mode === 4) answer = holder.left.value + holder.right.value
  else if (mode === 5) answer = -0
  else if (mode === 6) answer = null
  else answer = false
  return answer
}

record("reused-results", () => {
  const box = {left: {value: 2}, right: {value: 5}, label: "retained text spanning several bytes"}
  const results = []
  for (let i = 0; i < 32; i++) {
    const x = pick(box, i % 8)
    if (x === box.left || x === box.right) {
      x.value += i + 1
      results.push(x.value)
    } else if (x === undefined) results.push("undefined")
    else if (x === 0 && 1 / x < 0) results.push("-zero")
    else results.push(x)
  }
  return [results, box.left.value, box.right.value]
})

function selectMember(parent, right) {
  const first = parent.left
  const second = parent.right
  const result = right ? second : first
  return result
}

record("last-container", () => {
  const saved = []
  for (let i = 0; i < 11; i++) {
    const object = selectMember({left: {id: i}, right: {id: -i}}, i % 3 === 1)
    saved.push(object)
  }
  const ids = []
  for (const object of saved) ids.push(object.id)
  return ids
})

function replace(current, i) {
  if (i % 3 === 1) throw {index: i, before: current}
  return {value: current.value + i}
}

function throughCatch(start) {
  let current = start
  let observed = 0
  for (let i = 1; i < 20; i++) {
    try {
      current = replace(current, i)
    } catch (error) {
      observed += error.before === current ? current.value + error.index : -1000
    }
  }
  return [current.value, observed]
}

record("handler-owner", () => [throughCatch({value: 3}), throughCatch({value: -5})])

function sampler(seed) {
  let keep = seed
  return function sample(data, key, n) {
    const previous = keep
    let x = data[key]
    if (x !== undefined) keep = x
    let value = x === undefined ? 0 : x.value
    for (let i = 0; i < n; i++) {
      let y = value + i
      if (i % 2 === 0) y = y * 2
      value = y - 1
    }
    return [previous.value, keep.value, value, x === undefined]
  }
}

record("short-loops-and-captures", () => {
  const sample = sampler({value: -1})
  const data = [{value: 7}, {value: 2}]
  const rows = []
  for (let i = 0; i < 12; i++) rows.push(sample(data, i % 3, i % 5))
  return rows
})

function wide(a, b, c, d, e, f, g, h) {
  const left = [a, b, c, d]
  const right = [e, f, g, h]
  return [left[0] === right[0], left[1], right[2], left[3] === undefined, right[3] === undefined]
}

record("missing-arguments", () => {
  const a = {value: 8}
  return [
    wide(a, a, a, a, a, a, a, a),
    wide(a, "short", 10),
    wide(a, 44, false, undefined, a, 17, "longer than an inline word"),
    wide()
  ]
})
