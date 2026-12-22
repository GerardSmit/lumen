// The same captured lane can alternate between ordinary lists and
// resizable views. A getter, fractional key or a hole must retry safely.
let source = [1, 2, 3], calls = 0
function score(i) { return source[i] * 3 + 0.25 }
function zero(i) { return source[i] === 0 }
function text(i) { return source[i] === 'x' }
const result = []
function probe(data) {
  source = data
  let sum = 0, zeros = 0
  for (let n = 0; n < 180; n++) {
    sum += score(n % 3)
    if (zero(n % 3)) zeros++
  }
  result.push([sum, zeros, score(1.5), score(-1), score(3), text(1)])
}
probe([2, -0, 4])
probe(new Int16Array([0, -2, 7]))
probe([1, , 0])
probe([1, 'x', 2])
probe({0: 0, get 1() { calls++; return 4 }, 2: 5, get '1.5'() { return 12 }})
const b = new ArrayBuffer(6, {maxByteLength: 10}), words = new Uint16Array(b)
words.set([3, 5, 0])
probe(words)
b.resize(3)
probe(words)
b.resize(8)
probe(words)
console.log(JSON.stringify([result, calls]))
