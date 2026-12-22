// Fresh inputs, reordered fields, captured identity and observable escape.
function area(p) { return p.across * p.down }
function relay(p) { return area(p) + p.down }
function sample(x, y) { return relay({ down: y, across: x }) }
const out = []
for (let i = 0; i < 32; ++i) out.push(sample(i, i + 1))
out.push(sample('2', 4), sample(0, 1), sample(true, 3))
out.push(Object.is(area({ across: 1, down: -0 }), -0))
let fn = area
let seen
function capture(p) { seen = p; p.down++; return p.across }
function dynamic(x) { return fn({ across: x, down: x + 1 }) }
for (let i = 0; i < 20; ++i) out.push(dynamic(i))
fn = capture
out.push(dynamic(4), seen.down)
fn = area
out.push(dynamic(5))
function escape(x) {
  const p = { across: x, down: x }
  const value = area(p)
  p.down = 4
  return [p, value]
}
out.push(escape(3))
const replacing = { valueOf() { fn = capture; return 5 } }
out.push(dynamic(replacing))
out.push(dynamic(8), seen.down)
fn = area
try { dynamic({ valueOf() { throw 'stop' } }) } catch (e) { out.push(e) }
console.log(JSON.stringify(out))
