// Functions and primitive values as objects.

// The methods of functions as values: borrowed, bound and applied.
const uncurry = (f) => Function.prototype.call.bind(f);
const join = uncurry(Array.prototype.join);
const has = uncurry(Object.prototype.hasOwnProperty);
const slice = uncurry(String.prototype.slice);
console.log(join([1, 2, 3], '-'), has({ a: 1 }, 'a'), has({ a: 1 }, 'b'), slice('borrowed', 0, 6));

const { call, apply, bind } = Function.prototype;
function show(...rest) { return this.name + ':' + rest.join(); }
console.log(call.call(show, { name: 'call' }, 1, 2));
console.log(call.call(apply, show, { name: 'apply' }, [3, 4]));
console.log(call.call(bind, show, { name: 'bind' }, 5)(6));
console.log(Function.prototype.call === call, typeof Function.prototype.bind, Function.prototype.missing);

const max = Function.prototype.apply.bind(Math.max, null);
console.log(max([4, 9, 2]), [' a ', 'b '].map(Function.prototype.call, String.prototype.trim).join('|'));

// Private members, computed keys and `super` go through operations of their own.
class Account {
  static #count = 0;
  #balance = 0;
  constructor(start) { this.#balance = start; Account.#count++; }
  #add(n) { this.#balance += n; return this; }
  deposit(n) { return this.#add(n).#balance; }
  static made() { return Account.#count; }
  static owns(o) { return #balance in o; }
}
const account = new Account(5);
let total = 0;
for (let i = 0; i < 2000; i++) total = account.deposit(1);
console.log(total, Account.made(), Account.owns(account), Account.owns({}));
try { account.deposit.call({}); } catch (e) { console.log(e.name); }

const order = [];
const key = { toString() { order.push('key'); return 'k'; } };
const made = { [key]: order.push('value') };
made[key] = made.k + 1;
console.log(JSON.stringify(made), order.join());
class Base { get v() { return this.w; } }
class Heir extends Base { w = 7; read() { return super.v + super['v']; } }
console.log(new Heir().read());

// Objects that stand for primitive values.
const text = new String('abc'), number = new Number('12'), flag = new Boolean();
console.log(typeof text, text !== new String('abc'), text + 'd', number + 1, flag.valueOf(), text.toUpperCase(), text.length, text[1]);
console.log(text instanceof String, number instanceof Number, number.toFixed(1), JSON.stringify({ text, number, flag }));
