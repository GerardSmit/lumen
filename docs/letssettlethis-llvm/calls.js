// Compare the scalar outputs in a fresh JS process and standalone managed AOT.
const rows = [{ n: 2 }, { n: 5 }, { n: 8 }, { n: 11 }]
function predicates(values, limit) {
  let visits = 0
  const found = values.find((row, i, owner) => {
    visits++
    return owner === values && row.n + i > limit
  })
  const any = values.some(row => { visits++; return row.n === limit })
  const all = values.every(row => { visits++; return row.n < limit })
  console.log("predicates", limit, found ? found.n : -1, any, all, visits)
}
predicates(rows, 5)
predicates(rows, 11)
predicates(rows, 30)

function variadic(row, ...rest) {
  return row.n + rest.length + rest[0] + (rest[1] === rows ? 100 : 0)
}
function offset(row) { return this.bias + row.n }
const bound = offset.bind({ bias: 20 })
const packed = rows.map(variadic)
console.log("arguments", packed[0], packed[3], rows.map(bound)[2],
  rows.reduce((total, row, i, owner) => total + row.n + i + owner.length, 0))

function nested(limit) {
  let checks = 0
  const result = rows.some(left => rows.some(right => {
    checks++
    return left !== right && left.n + right.n === limit
  }))
  console.log("nested", limit, result, checks)
}
nested(13)
nested(100)

function recovery() {
  let calls = 0
  try {
    rows.map(row => {
      calls++
      if (row.n === 8) throw 17
      return row.n
    })
  } catch (error) {
    console.log("caught", error, calls)
  }
  console.log("after", rows.find(row => row.n > 5) === rows[2], calls)
}
recovery()

function choose(k) {
  return k ? (x => x.n * 2) : (x => x.n + 1)
}
for (let i = 0; i < 6; i++) {
  const fn = choose(i % 2)
  console.log("callee", fn(rows[0]), rows.map(fn)[1])
}
