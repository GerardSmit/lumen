// A mutable receiver, shadowing across the prototype chain and a replacement
// during evaluation of the argument at a previously populated call site.
(() => {
  const box = {}, other = {}
  const a = new WeakMap(), b = new WeakMap(), out = []
  a.set(box, 41)
  b.set(box, 82)
  const read = (m, k) => m.get(k)
  for (const m of [a, a, b, b, a]) out.push(read(m, box))
  a.set(other, 7)
  out.push(read(a, other))
  const own = (k) => k === box ? 3 : 4
  a.get = own
  out.push(read(a, box), read(a, other))
  delete a.get
  out.push(read(a, box))
  const base = Object.getPrototypeOf(a)
  const parent = Object.create(base)
  const child = Object.create(parent)
  Object.setPrototypeOf(a, child)
  out.push(read(a, box), read(a, box))
  parent.get = () => -4
  out.push(read(a, box))
  delete parent.get
  out.push(read(a, box))
  const swap = () => { a.get = own; return box }
  function arg(f) { return a.get(f()) }
  out.push(arg(() => box), arg(() => box), arg(swap), arg(() => box))
  delete a.get
  let calls = 0
  Object.defineProperty(child, 'get', {get() { ++calls; return () => calls * 3 }})
  out.push(read(a, box), read(a, box), calls)
  Object.setPrototypeOf(a, base)
  out.push(read(a, box), read(b, box))
  console.log(JSON.stringify(out))
})()
