const show = (name, value) => console.log(name + ': ' + value);
const attempt = f => { try { return String(f()); } catch (e) { return e.constructor.name; } };
// Each test runs often enough for what a call site keeps to be used.
const often = f => { const seen = []; for (let i = 0; i < 6; i++) seen.push(attempt(f)); return seen.join(' '); };

class Base { method() { return 1; } get read() { return 2; } }
class Derived extends Base { constructor() { super(); this.own = 1; } }
const plain = { x: 1, y: undefined };
const bare = Object.assign(Object.create(null), { x: 1, y: undefined });
const child = Object.create(plain, { z: { value: 3 } });
const dictionary = {};
for (let i = 0; i < 300; i++) dictionary['k' + i] = i;
const numbered = {};
for (let i = 0; i < 50; i++) numbered[i * 7] = i;
const list = [1, 2, 3];
const holes = [1, , 3];
const objects = { plain, bare, child, instance: new Derived(), dictionary, numbered, list, holes };

const names = ['x', 'y', 'z', 'own', 'method', 'read', 'k5', 'k300', '7', '8', '0', '1', '2', '5', '-1', '1.5', '01', 'length', 'toString', 'hasOwnProperty', 'constructor'];
const numbers = [0, 1, 2, 5, 7, 8, -1, 1.5, 343, 4294967295, 4294967296, -0];
const each = title => {
    for (const label in objects) {
        const o = objects[label];
        const row = [];
        for (const k of [...names, ...numbers]) row.push((k in o ? 1 : 0) + (Object.hasOwn(o, k) ? 2 : 0));
        show(title + ' ' + label, row.join(''));
    }
};
each('first');
each('again');

for (const label of ['plain', 'bare', 'child', 'dictionary', 'plain', 'bare']) {
    const o = objects[label];
    show('call on ' + label, often(() => o.hasOwnProperty('x')) + ' / ' + often(() => o.hasOwnProperty('k5')));
}
// One call site for objects with the same fields, one of them without a prototype.
const ask = o => attempt(() => o.hasOwnProperty('x'));
show('one site', [plain, plain, bare, plain, bare, bare, plain].map(ask).join(' '));
show('constants', [plain, bare, child, dictionary].map(o => ['x' in o, 'missing' in o, 'toString' in o]).join(' '));

dictionary.hasOwnProperty = () => 'own';
show('own method', ask(dictionary));
delete dictionary.hasOwnProperty;
show('own method gone', ask(dictionary));
plain.hasOwnProperty = () => 'inherited';
show('inherited method', ask(child));
delete plain.hasOwnProperty;
show('inherited method gone', ask(child));

const absent = () => ['added' in plain, 'added' in bare, 'added' in dictionary, 'added' in list, 9 in plain, 9 in dictionary, 9 in bare].map(Number).join('');
show('before additions', often(absent));
Object.prototype.added = 1;
show('a name on all objects', often(absent));
Object.prototype[9] = 1;
show('a number on all objects', often(absent));
delete Object.prototype.added;
delete Object.prototype[9];
show('after them', often(absent));
Array.prototype.added = 1;
show('additions to lists', often(absent));
delete Array.prototype.added;
show('without them', often(absent));

show('hole', often(() => [1 in holes, Object.hasOwn(holes, 1), holes.hasOwnProperty(1), 3 in holes]));
list.length = 1;
show('shorter list', often(() => [0 in list, 1 in list]));
list.named = 1;
show('named field of a list', often(() => ['named' in list, 'other' in list, 1 in list]));
Object.setPrototypeOf(list, null);
show('list without a prototype', often(() => ['named' in list, 0 in list, 1 in list, 9 in list]));
Object.setPrototypeOf(plain, { 9: 1, below: 1 });
show('another prototype', often(() => [9 in plain, 'below' in plain, 'x' in plain, 8 in plain]));

let asked = 0;
const proxy = new Proxy({ x: 1 }, { has(target, key) { asked++; return key === 'y'; } });
show('proxy', often(() => ['x' in proxy, 'y' in proxy, 3 in proxy]) + ' ' + asked);
const over = Object.create(proxy);
show('over a proxy', often(() => ['x' in over, 'y' in over, 3 in over]) + ' ' + asked);
const symbol = Symbol('s');
show('symbol', often(() => [symbol in plain, symbol in { [symbol]: 1 }, Object.hasOwn({ [symbol]: 1 }, symbol)]));
show('no object', attempt(() => 'x' in 5) + ' ' + attempt(() => 'x' in 'text') + ' ' + attempt(() => Object.hasOwn(null, 'x')) + ' ' + Object.hasOwn('ab', 1) + ' ' + Object.hasOwn('ab', 2) + ' ' + Object.hasOwn('ab', 'length'));

let count = 0;
for (let i = 0; i < 300; i += 3) delete dictionary['k' + i];
for (let i = 0; i < 300; i++) count += ('k' + i in dictionary) + Object.hasOwn(dictionary, 'k' + i);
show('after deletes', count);
count = 0;
for (let i = 0; i < 400; i++) { if (i in numbered) delete numbered[i]; count += (i in numbered) + Object.hasOwn(numbered, i) + (i + 1 in numbered); }
show('numbers after deletes', count);
