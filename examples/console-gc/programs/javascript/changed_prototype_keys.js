function names(object) {
    const keys = [];
    for (const key in object) keys.push(key);
    return keys.join(',');
}

function Item(n) { this.n = n; }
Item.prototype.inc = function () { ++this.n; };
Item.prototype.shared = 1;
const item = new Item(4);
console.log([names(item), Object.keys(Item.prototype), item.constructor === Item].join('|'));
Object.defineProperty(item, 'shared', { get() { throw 1; }, configurable: true });
console.log(names(item));
delete item.shared;
delete Item.prototype.inc;
Item.prototype.extra = 2;
console.log(names(item));

class Derived extends Item { method() {} }
Derived.prototype.own = true;
console.log(names(new Derived(7)));
const parent = { constructor: Item, x: 1 };
const child = Object.create(parent);
child.y = 2;
console.log(names(child));

const error = new TypeError('bad');
TypeError.prototype.extra = 3;
console.log([names(error), error.name, error.message].join('|'));

const date = new Date(42);
console.log([names(date), Object.keys(Date.prototype).length, date.getTime()].join('|'));
Date.prototype.format = function () { return this.getTime(); };
console.log([names(date), date.format()].join('|'));
console.log([Uint8Array, DataView, WeakMap, WeakSet, WeakRef].map(C => names(C.prototype)).join('|'));
