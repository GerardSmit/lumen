// Destructuring follows the actual argument at each call, including after
// a throwing getter, a deleted field and a different constructor's object.
(() => {
  let cap = 9
  function fits({ width: a, height: b }) {
    return Number.isInteger(a) && Number.isInteger(b) && a >= 0 && b >= 0 && a < cap && b < cap
  }
  function test(rect) { return fits(rect) }
  const ordinary = {width: 3, height: 7}, trace = [], result = []
  const watched = {
    get width() { trace.push(1); cap = 6; return 5 },
    get height() { trace.push(2); return 6 }
  }
  const inherited = Object.create({width: 6, height: 7})
  const throwing = {get width() { trace.push(3); throw 'late' }, get height() { trace.push(4); return 2 }}
  for (const rect of [ordinary, ordinary, ordinary, {height: -0, width: 3}, inherited,
                        watched, ordinary, {width: 5}, throwing, undefined, null, ordinary, 42]) {
    try { result.push(test(rect)) } catch (e) { result.push(e === 'late' ? 77 : 'caught') }
  }
  const original = Number.isInteger
  Number.isInteger = (v) => { trace.push(v); return true }
  result.push(test({width: 1.5, height: 2}))
  Number.isInteger = original
  result.push(test(ordinary))
  function check(v) { return !v }
  const truth = [ordinary, [], [1], null, undefined, -0, NaN, -1, 'a', '', 'abcdefgh', function () {}]
  for (const v of truth) result.push(check(v))
  function fold(xs, lookup) {
    let n = 0
    for (const i of xs) n += lookup[i] + 1
    return n
  }
  const values = new Int32Array([0, 7, 4, -2])
  result.push(fold([3, 0, 1, 2], values))
  result.push(fold([1, 2, 1, 3], {1: 2, get 2() { trace.push(6); return 'a' }, 3: -1}))
  console.log(JSON.stringify([result, trace]))
})()
