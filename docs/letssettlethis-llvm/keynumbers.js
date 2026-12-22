// Map and Set expose Number keys even when their storage uses an integer.
(() => {
  const values = [], entries = []
  function note(k) {
    return [typeof k, String(k), typeof k === 'number' && k === 0 && 1 / -k < 0]
  }
  const m = new Map(), s = new Set()
  for (const k of [-0, 0, '0', 1, '1', NaN, NaN, false, 1.5, 9007199254740992]) {
    m.set(k, String(k))
    s.add(k)
  }
  m.forEach((v, k) => entries.push([note(k), m.has(k), v]))
  for (const pair of m.entries()) entries.push([note(pair[0]), pair[1]])
  for (const k of m.keys()) values.push(note(k))
  for (const k of s.values()) values.push([note(k), s.has(k)])
  const decimal = (x, y) => [1 / (x * y) < 0, x - y, x % y !== x % y]
  console.log(JSON.stringify([m.size, s.size, entries, values,
    decimal('-0', '1'), decimal('1', '0'), decimal('9007199254740993', '9007199254740992')]))
})()
