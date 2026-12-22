const out = []
function any(o) {
  return !o || o.marker === 'a' || o.marker === 'bb' || o.marker === 'last-possibility'
}
function all(o) {
  return !!o && o.marker !== 'a' && o.marker !== 'bb' && o.marker !== 'last-possibility'
}
let reads = 0
const dynamic = { get marker() { reads++; return reads % 3 === 0 ? 'bb' : 'different' } }
for (let i = 0; i < 250; i++) {
  for (const o of [null, { marker: 'a' }, { marker: 'bb' }, { marker: '' },
    { marker: 'last-possibility' }, { marker: false }, { marker: 0 }, dynamic]) {
    out.push([any(o), all(o)])
  }
}
console.log(JSON.stringify([out, reads]))
