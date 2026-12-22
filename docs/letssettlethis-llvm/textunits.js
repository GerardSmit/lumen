// Compare the output in a fresh JS process and standalone managed AOT.
function readUnit(receiver, index) {
  return receiver.charCodeAt(index)
}

function sumUnits(s) {
  let total = 0
  for (let i = 0; i < s.length; i++) total += readUnit(s, i)
  return total
}

const shortText = "a\0Z"
const longText = "abcdefg\0hijklmnopqrstuvwxyz"
for (let pass = 0; pass < 3; pass++) {
  console.log("units", sumUnits(shortText), sumUnits(longText), sumUnits("é😀Z"))
}
console.log("indexes", readUnit("abc", -0), readUnit("abc", 1.5),
  readUnit("abc", "2"), readUnit("abc", NaN), "abc".charCodeAt())
console.log("utf16", readUnit("a😀abcdefgh", 1), readUnit("a😀abcdefgh", 2))
const joined = "xy".repeat(80) + "ab".repeat(80)
console.log("join", readUnit(joined, 159), readUnit(joined, 160))

function readAfter(receiver, makeIndex) {
  return receiver.charCodeAt(makeIndex())
}
const own = {
  bias: 100,
  charCodeAt(i) { return this.bias + i }
}
function replace() {
  own.charCodeAt = function (i) { return this.bias - i }
  own.bias = 50
  return 3
}
console.log("order", readUnit(own, 3), readAfter(own, replace),
  readUnit(own, 3), readUnit(shortText, 2))
let reads = 0
const accessor = {
  get charCodeAt() {
    reads++
    return function (i) { return reads * 10 + i }
  }
}
console.log("getter", readUnit(accessor, 1), readUnit(longText, 2),
  readUnit(accessor, 2), reads)

console.log("extra", "abc".charCodeAt(1, 2), "abc".charCodeAt(1, -100),
  1 / -"\0".charCodeAt(0))
for (const index of [-1, 3, 10, Infinity, -Infinity, NaN, -0.5]) {
  const value = readUnit("abc", index)
  console.log("boundary", Number.isNaN(value), value)
}
