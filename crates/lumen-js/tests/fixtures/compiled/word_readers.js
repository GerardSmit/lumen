function joinWord(n, last) {
    let h = -0;
    for (let i = 0; i < n; ++i) {
        h = i === n - 1 ? last : (Math.imul(h, 31) + i) | 0;
    }
    return [1 / h, h >>> 0, ~h, h | 0, Math.imul(h, -1)].join("/");
}
function product(x, y) {
    const a = x | 0, b = y | 0;
    const n = a * b;
    return [n | 0, Math.imul(a, b), n === 0 && 1 / n < 0].join("/");
}
const words = [2147483647, 1, -3, 5];
const packed = new Int32Array(words);
function sum() {
    let s = 0;
    for (let i = 0; i < words.length; ++i) s = (s + words[i]) | 0;
    for (let i = 0; i < packed.length; ++i) s = (s - packed[i]) | 0;
    return s;
}
for (let i = 0; i < 200; ++i) {
    sum();
    joinWord(16, i);
    product(i, 17);
}
console.log(joinWord(0, 7));
console.log(joinWord(16, -0.5));
console.log(joinWord(16, NaN));
console.log(joinWord(16, -2147483648));
console.log(joinWord(16, 4294967296));
console.log(joinWord(16, 9007199254740992));
console.log(product(2147483647, 2147483647));
console.log(product(-1, 0));
function quotients(a, b) {
    const x = a | 0, y = b | 0;
    return [x / y, x % y, 1 / (x % y), (x / y) | 0, (x % y) | 0].join("/");
}
console.log(quotients(-4, 2));
console.log(quotients(5, -2));
console.log(quotients(-7, 0));
console.log(quotients(0, 0));
console.log(sum());
const alias = words;
alias[3] = 4.5;
console.log(sum());
alias.pop();
packed[2] = 4;
console.log(sum());
Object.defineProperty(alias, 2, { get() { alias.push(10); return 5; } });
console.log(sum());
