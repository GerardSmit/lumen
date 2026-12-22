// A matching function name is a prediction, even when it is unique.
// The same property can hold a record, a callable or an accessor.
function envelope(a) { return a * 2 }
function measured(sheet, q) {
  const part = sheet.cells[q.col]
  return !part || part.flag === "free"
}
function select(box, i) {
  return measured(box.envelope, {col: i, row: i + 1})
}
const left = {cells: [{flag:"free"}, null, {flag:"full"}]}
const right = {cells: [{flag:"full"}, {flag:"free"}, null]}
let effects = 0
const dynamic = {get cells() { effects++; return right.cells }}
const out = []
for (let i = 0; i < 40; ++i) {
  out.push(select({envelope: i % 4 === 3 ? right : left}, i % 3))
}
envelope.cells = right.cells
out.push(select({envelope}, 1), envelope(5), select({envelope:dynamic}, 0), effects)
try { select({envelope:null}, 1) } catch (_) { out.push("caught") }
console.log(JSON.stringify(out))
