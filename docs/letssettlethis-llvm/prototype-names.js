// An extension and its replacement must be visible to existing objects.
const result = []
const a = { x: 1 }, b = { x: 2, z: 'present' }
const parent = Object.create(null)
const bare = Object.create(null)
Object.setPrototypeOf(a, parent)
for (let i = 0; i < 80; i++) {
  if (i === 17) Object.prototype.gone = 15
  if (i === 21) parent.gone = 22
  if (i === 43) Object.prototype.gone = 32
  if (i === 60) delete parent.gone
  if (i === 70) delete Object.prototype.gone
  if (i === 75) Object.defineProperty(parent, 'gone', {get() { return this.x + 2 }})
  if (i % 5 === 0) result.push([a.gone, b.gone, bare.gone, b.z])
}
console.log(JSON.stringify(result))
