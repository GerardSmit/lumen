function make(items) {
  function choose(i) { if (items[i]) return 11; return 3 }
  function keep(i) { const saved = items[i]; if (saved) return saved; return -1 }
  const out = []
  for (let i = 0; i < 80; ++i) {
    const j = i % 6
    out.push(choose(j), keep(j))
  }
  return out
}
let n = 0
const sparse = [0, true, , false, null, '']
Object.defineProperty(sparse, '2', { get() { ++n; return 7 } })
console.log(JSON.stringify([make([false, true, null, -0, NaN, 0.125]),
  make(new Uint8Array([0,2,1,7,0,9])), make(new Float32Array([0,-0,NaN,2,3,-4])),
  make(sparse), n]))
