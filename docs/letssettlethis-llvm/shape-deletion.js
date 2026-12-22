function read(o) { return [o.a, o.b, o.c, Object.keys(o)] }
const state = {a: 1, b: 2}
const events = []
for (let i = 0; i < 80; i++) {
  state.c = i
  events.push(read(state))
  delete state.c
  events.push(read(state))
}
state.c = 9
delete state.b
state.b = 8
events.push(read(state))
const parent = {b: -1}
const derived = Object.create(parent)
derived.a = 10
derived.b = 21
delete derived.b
events.push(read(derived))
console.log(JSON.stringify(events))
