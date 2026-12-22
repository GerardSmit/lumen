// Standalone classic script. Run it in a fresh process. The first assignment
// creates the same global binding in a Node script and in a classic JS realm.
lumenAuditMutable = function initialOffset(n) { return n + 1 }
function auditThroughGlobal(n) { return lumenAuditMutable(n) }
function auditKey(a, b) { return a + b }
const slotName = auditKey("lumenAudit", "Mutable")
for (let i = 0; i < 5; i++) {
  if (i === 2) globalThis[slotName] = function newOffset(n) { return n + 100 }
  console.log("global", i, lumenAuditMutable(i), auditThroughGlobal(i), globalThis[slotName](i))
}
delete globalThis[slotName]

// The callee is selected before its arguments. The field value is read after
// the second argument has run, and the next call sees the replacement.
function auditOnReceiver() {
  function project(p, bias) { return p.x + bias }
  function other(p, bias) { return p.x - bias }
  function invoke(receiver, p, k) { return receiver.project(p, k()) }
  const receiver = {project}
  const p = {x: 4, y: 1}
  function stable() { return 3 }
  function change() { receiver.project = other; p.x = 10; return 3 }
  console.log("order", invoke(receiver, p, stable), invoke(receiver, p, stable),
    invoke(receiver, p, change), invoke(receiver, p, stable))
}
auditOnReceiver()

// A numeric site must not cache a getter result or replace inherited access.
function auditFields() {
  let gets = 0
  function twice(p) { return p.x + p.x }
  const plain = {x: 2, y: 1}
  const reversed = {y: 7, x: 8}
  const dynamic = {get x() { gets++; return gets }}
  const inherited = Object.create({x: 11})
  const points = [plain, plain, reversed, dynamic, inherited, plain]
  for (let i = 0; i < points.length; i++) console.log("read", i, twice(points[i]), gets)
}
auditFields()

function auditClosure() {
  let bias = 2
  let child = function original(n) { return n + 5 }
  function invoke(p) { return child(p.x) + bias }
  const point = {x: 6}
  for (let i = 0; i < 7; i++) {
    if (i === 2) bias = -3
    if (i === 3) child = function second(n) { return n * 4 }
    if (i === 5) { bias = 7; point.x = 3 }
    console.log("capture", i, invoke(point))
  }
}
auditClosure()

function auditMath() {
  const multiply = Math.imul
  function product(n) { return Math.imul(n, 3) }
  function observe(n) { return product(n) }
  function change() { Math.imul = function replaced(a, b) { return a + b }; return 5 }
  console.log("native", observe(5), observe(5), Math.imul(change(), 3), observe(5))
  Math.imul = multiply
  console.log("restored", observe(5), observe(5))
}
auditMath()
