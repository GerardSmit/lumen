// Reusing a compiled body must still read the actual closure's environment.
function offset(delta) { return x => x + delta }
function transform(point) { return x => x * point.scale + point.dx }
function shifted(f, x) { return f(x) }
function combine(f) { return x => f(x) + 1 }
function counter(delta) { return x => x + delta++ }
function viaSome(limit) { return [1, 4, 7].some(value => value > limit) }
const a = offset(3), b = offset(-5), c = offset('6')
const p = { scale: 2, dx: 4 }
const d = transform(p), e = combine(d), n = counter(9)
const output = []
for (let i = 0; i < 12; i++) {
    output.push([shifted(a, i), shifted(b, i), shifted(c, i), d(i), e(i), n(i), viaSome(i)])
    p.scale = i < 8 ? i + .5 : '3'
    p.dx = i % 2 ? i : 1
}
console.log(JSON.stringify(output))
