// The program names neither an error nor what values of the library inherit from. What it runs may still ask for them.
const plain = Object.create(Object.prototype);
console.log(String(plain) + ' ' + isNaN(plain) + ' ' + isNaN({}));
let n = 0;
for (let i = 0; i < 100; i++) if (isNaN(Object.create(Object.prototype))) n++;
console.log('' + n);

// A call of the library is looked up once for all ways that lead to it, also for the rare one.
const most = (a, b) => Math.max(3, ...[a, b]);
const least = (a, b) => Math.min(...[a, b]);
const text = (a, b) => String.fromCharCode(...[a, b], 67);
const all = () => { let out = ''; for (let i = 0; i < 3; i++) out += most(i, 4) + ' ' + least(i, 4) + ' ' + text(65 + i, 66) + '; '; return out; };
console.log(all());
const steps = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { for (let i = this.length - 1; i >= 0; i--) yield this[i] + 1; };
console.log(all());
Array.prototype[Symbol.iterator] = steps;
console.log(all());
