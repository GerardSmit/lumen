// A callback observes replacements at later positions. Appending cannot
// extend a traversal and deleting a position affects search and map differently.
function show(label, test) {
  try { console.log(label + " " + JSON.stringify(test())) }
  catch (e) { console.log(label + " threw") }
}

show("some", function () {
  const a = [3, 5, 7, 11]
  const visited = []
  const hit = a.some((x, i, whole) => {
    visited.push([x, i, whole === a])
    if (i === 0) { delete a[1]; a[2] = 17; a.push(19) }
    return x === 17
  })
  return [hit, visited, a]
})

show("every-shrinks", function () {
  const a = [2, 4, 5]
  const log = []
  const hit = a.every(function (x, i, list) {
    log.push([i, x, this.n])
    if (i === 0) list.length = 1
    return x % this.n === 0
  }, {n: 2})
  return [hit, log, a]
})

show("missing", function () {
  const a = [0, , 2, 3]
  const log = []
  const end = a.findIndex((x, i) => {
    if (i === 0) delete a[2]
    log.push([i, x === undefined])
    return i === 3
  })
  const previous = a.findLast((x, i) => {
    if (i === 3) a[2] = 41
    return x === 41
  })
  const pos = a.findLastIndex((x, i) => x === undefined)
  return [log, end, previous, pos]
})

show("mapped", function () {
  const a = [1, 2, , 4]
  const result = a.map((v, i) => {
    if (i === 0) { a[2] = 3; delete a[3]; a.push(13) }
    return v + 10
  })
  const second = a.filter((v, i) => {
    if (i === 0) a[1] = 20
    return v > 4
  })
  return [result, 3 in result, second, a]
})

show("fold", function () {
  const a = [, 1, 2, 3]
  const left = a.reduce((acc, x, i) => {
    if (i === 2) a[3] = 10
    return acc + x
  })
  const right = a.reduceRight((acc, x, i) => {
    if (i === 3) a[1] = 7
    return acc * 10 + x
  }, 0)
  return [left, right]
})

show("views", function () {
  const a = new Uint16Array([2, 4, 6, 8])
  const b = new Uint16Array(a.buffer)
  const visited = []
  a.forEach((v, i) => { visited.push(v); if (i === 0) b[1] = 15 })
  const end = a.find((v, i) => { if (i === 1) b[3] = 21; return v === 21 })
  return [visited, end, a[3]]
})

show("effects", function () {
  const a = [3, 4]
  let count = 0
  try { a.forEach((v, i) => { count++; if (i === 0) throw 29 }) }
  catch (e) { count += e }
  try { [].some(42) } catch (e) { count++ }
  try { [, ,].reduce(x => x) } catch (e) { count++ }
  return count
})
