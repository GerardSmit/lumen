// Keep the same conversion object while unrelated prototype writes
// invalidate table proofs. Then switch the actual function.
let current = Number
function use(x) { return current(x) }
const out = []
for (let i = 0; i < 28; i++) {
  Object.prototype.epochMarker = i
  if (i === 12) current = x => x ? 123 : 456
  if (i === 18) current = Number
  out.push(use(i % 2 === 0), use(null), use('3'), use(-i))
}
delete Object.prototype.epochMarker
console.log(JSON.stringify(out))
