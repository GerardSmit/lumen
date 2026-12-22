// A lookup returns the current owner. Replacing or collecting another
// entry cannot change a reference already delivered to the caller.
(() => {
  function probe(map) {
    const keys = [], keep = [], out = []
    for (let i = 0; i < 75; i++) keys.push({id: i % 3})
    for (let i = 0; i < keys.length; i++) map.set(keys[i], {value: i})
    const read = key => map.get(key)
    let sum = 0
    for (let i = 0; i < keys.length; i++) {
      const current = keys[i]
      const old = read(current)
      keep.push(old)
      current.id = -1
      if (i % 5 === 0) map.delete(current)
      else map.set(current, {value: 500 - i})
      const now = read(current)
      if (now !== undefined) sum += now.value
      old.value += 3
      if (read({id: -1}) !== undefined || now === old) throw Error('object identity')
    }
    out.push(sum, keep[0].value, keep[37].value, keep[74].value)
    let coerced = 0
    const a = {toString() { coerced++; return 'k' }}
    const b = {toString() { coerced++; return 'k' }}
    for (const value of [undefined, null, false, 0, 'a retained string longer than a word']) {
      map.set(a, value)
      out.push(map.has(a), read(a) === value, read(b) === undefined)
    }
    map.set(b, a)
    out.push(read(b) === a, map.delete(a), map.has(a), read(b) === a, coerced)
    return out
  }
  console.log(JSON.stringify([probe(new Map()), probe(new WeakMap())]))
})()
