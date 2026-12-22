// Exercise private value cursors over a live list, independent nested
// loops, holes, early exits and an iterator supplied by the program.
(() => {
  const out = []
  function collect(a, edit) {
    const seen = []
    for (const x of a) {
      seen.push(x)
      if (edit) edit(a, seen.length)
      if (seen.length === 9) break
    }
    out.push(seen)
  }
  collect([1, 2, 3, 4])
  collect([1, 2, 3], (a, n) => { if (n === 1) a.push(9) })
  collect([5, 6, 7], (a, n) => { if (n === 1) a.length = 1 })
  collect([1, 2, 3], (a, n) => { if (n === 1) delete a[1] })
  collect([{}, 3, 4], (a, n) => { if (n === 1) a[1] = {changed: n} })
  collect([])
  const named = [7, 8, 9]
  named.extra = 55
  collect(named)
  const hooked = [1, 2, 3]
  hooked[Symbol.iterator] = function() {
    let n = 0
    return {next() { n++; return {done: n > 2, value: 10 * n} }}
  }
  try { collect(hooked) } catch (e) { out.push('threw') }
  const both = []
  for (const x of [3, 4]) for (const y of [5, 6, 7]) {
    if (y === 7) break
    both.push(x * y)
  }
  console.log(JSON.stringify([out, both]))
})()
