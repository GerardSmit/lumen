function normal(text, at) { return text.charCodeAt(at) }
function strict(text, at) { 'use strict'; return text.charCodeAt(at) }
function read(get, text) {
  let sum = 0
  for (let k = 0; k < 100; k++) {
    for (let i = 0; i < text.length; i++) sum += get(text, i)
  }
  return [sum, get(text, 0), get(text, 1.5), get(text, -1), get(text, text.length)]
}
const out = []
for (const get of [strict, normal]) {
  for (const t of ['a', 'abcdefg', 'abcdefgh', 'aΩé', 'x🙂yz', 'shirt'.repeat(10).slice(3, 42)]) {
    out.push(read(get, t))
  }
}
console.log(JSON.stringify(out))
