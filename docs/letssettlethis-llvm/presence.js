// "in" consults descriptors without invoking their getters, even when a
// property is inherited. An invalid canonical number stops at a view.
const result = []
let gets = 0, names = 0
const name = {toString() { names++; return "present" }}
function probe(o) {
  result.push(name in o, Object.hasOwn(o, "present"), "missing" in o, gets, names)
}
function getter(o) {
  Object.defineProperty(o, "present", {
    configurable: true,
    get() { gets++; throw 31 }
  })
}
const parent = {}
const child = Object.create(parent)
getter(parent)
probe(parent)
probe(child)
getter(child)
probe(child)
delete child.present
probe(child)
delete parent.present
probe(child)
const proto = Uint8Array.prototype
const codes = new Uint8Array(2)
getter(proto)
probe(codes)
getter(codes)
probe(codes)
delete codes.present
delete proto.present
probe(codes)
result.push("length" in codes, "set" in codes, 1 in codes, -1 in codes, "-0" in codes)
const a = [,undefined, 3]
result.push(0 in a, "1" in a, "2" in a, 3 in a, "length" in a, "map" in a)
console.log(JSON.stringify(result))
