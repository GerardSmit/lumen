function make(n) {
  const saved = function (x) { /* π */ return n + x; };
  return saved;
}
const first = make(1), second = make(2);
console.log(String(first));
console.log('' + second);
console.log(Function.prototype.toString.call(first));
