// What an object converts to is the key, whatever it is used on.
const show = (...values) => console.log(values.map(String).join(' '));
const mark = Symbol('alpha');
const fields = { alpha: 1, [mark]: 2 };
const asSymbol = { [Symbol.toPrimitive]() { return mark; } };
const asHint = { [Symbol.toPrimitive](hint) { return hint; } };
const asText = { toString() { return 'alpha'; } };
show(fields[asSymbol], fields[asText], asSymbol in fields, asText in fields);
fields[asSymbol] = 5;
fields.string = 'by hint';
show(fields[mark], fields[asHint], { [asSymbol]: 3 }[mark]);
show(delete fields[asText], fields.alpha, delete fields[asSymbol], mark in fields);
class Named { static [asSymbol]() { return 9; } }
show(Named[mark]());

const list = [10, 20, 30];
const asNumber = { [Symbol.toPrimitive]() { return 1; } };
list[asNumber] = list[asNumber] + 1;
list[{ toString() { return '2'; } }] += 1;
show(list.join(), list[{ toString() { return '7'; } }], list[true], list[null]);

const asObject = { [Symbol.toPrimitive]() { return {}; } };
try { show(fields[asObject]); } catch (e) { show(e instanceof TypeError); }
fields.true = 'yes';
fields.null = 'nothing';
show(fields[{ [Symbol.toPrimitive]() { return true; } }], fields[{ [Symbol.toPrimitive]() { return null; } }]);
fields.alpha = 'kept';
show(fields[{ [Symbol.toPrimitive]: undefined, toString() { return 'alpha'; } }]);
