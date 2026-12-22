// The value, length and name hint must survive literal loads in cold and hot functions.
function matches(o) {
  return o.t === "" || o.t === "a\0b" || o.t === "seven77" || o.t === "eight888"
}
const obj = { "": 1, "a\0b": 2, seven77: 3, eight888: 4, "é": 5 }
let acc = 0
for (let i = 0; i < 250; ++i) {
  const keys = ["", "a\0b", "seven77", "eight888", "é"]
  for (const k of keys) acc += (matches({ t: k }) ? 4 : -1) * obj[k]
}
console.log(JSON.stringify([acc, obj.seven77, obj["a\0b"], matches({ t: "a" }), matches({ t: "seven7" })]))
