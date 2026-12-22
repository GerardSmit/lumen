const log = []
const out = []
function factory(delta) {
  function offset(p, q) { return {x: p.x + q + delta, y: p.y - delta} }
  let project = offset
  function run(a, b) {
    const point = {x: a + 1, y: b * 3}
    const {x, y} = project(point, b)
    return x - y
  }
  return {run, set(fn) { project = fn }, reset() { project = offset }}
}
const first = factory(3)
const second = factory(11)
for (let i = 0; i < 13; ++i) out.push([first.run(i, i + 1), second.run(-i, i)])
let escaped
first.set((point, value) => { escaped = point; log.push(value); return point })
out.push(first.run(3, 5))
escaped.x = 41
first.set(() => { throw 13 })
try { first.run(4, 6) } catch (e) { log.push(e) }
first.set(null)
try { first.run(2, 8) } catch (e) { log.push('missing') }
first.reset()
out.push(first.run(7, 1), escaped.x, escaped.y)
console.log(JSON.stringify([out, log]))
