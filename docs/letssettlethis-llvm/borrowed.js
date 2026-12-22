// Read-only chains through nested arrays, hidden accessors, late shape
// changes, short and long text. A missed guard must retry from the top.
function matches(v) {
  if (!v) return false
  return v.kind === 'stone' || 'reed' === v.kind || v.kind === 'permanent'
}
function select(box, i) {
  return matches(box.list[i])
}
function valid(point) {
  return point.row >= 0 && point.col > 1
}
function both(box, point) {
  return valid(point) && select(box, point.row)
}
const out = []
const a = { kind: 'stone' }
const b = { kind: 'clay' }
const box = { list: [a, b, null, false, 0, ''] }
const point = { row: 0, col: 2 }
for (let i = 0; i < 32; ++i) {
  point.row = i % 2
  out.push(both(box, point))
}
for (const x of [undefined, 'stone', 'reed', 'perm' + 'anent', 2, '', false, 0]) {
  b.kind = x
  out.push(select(box, 1))
}
for (let i = 0; i < 9; ++i) out.push(select(box, i - 1))
box.list[0] = { changed: true, kind: 'clay' }
out.push(select(box, 0))
delete box.list[0].kind
out.push(select(box, 0))
box.list[0].kind = 'reed'
out.push(select(box, 0))
let reads = 0
const hidden = { get kind() { ++reads; return reads % 2 ? 'clay' : 'reed' } }
box.list[1] = hidden
out.push(select(box, 1), reads)
box.list = [a, { get kind() { ++reads; throw 47 } }]
try { select(box, 1) } catch (e) { out.push(e, reads) }
out.push(both(box, { row: -1, get col() { throw 7 } }))
out.push(select({ get list() { ++reads; return [a] } }, 0), reads)
const inherited = Object.create({ kind: 'stone' })
out.push(select({ list: [inherited] }, 0))
console.log(JSON.stringify(out))
