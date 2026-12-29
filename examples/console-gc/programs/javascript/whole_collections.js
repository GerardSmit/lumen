// Sets and maps that are made of, copied to and spread as a whole give what stepping over them one at a time does.
const show = (name, value) => console.log(name + ": " + JSON.stringify(value));
const thrown = f => { try { return "no error: " + String(f()); } catch (e) { return e.name; } };
const list = it => { const out = []; for (const x of it) out.push(x); return out; };

const letters = new Map([["a", 1], ["b", 2], ["c", 3]]);
const numbers = new Set([3, 1, 2, 1, 3]);
show("spread", [[...numbers], [...letters], [...letters.keys()], [...letters.values()], [...letters.entries()], [...numbers.entries()]]);
show("from", [Array.from(numbers), Array.from(letters), Array.from(letters.keys()), Array.from(letters.values()), Array.from(numbers, x => x * 2)]);
show("sizes", [letters.size, numbers.size, new Set().size, new Map().size, new Set([undefined, null, undefined]).size]);

// Iterators that were stepped by hand go on where they are, and end.
const keys = letters.keys();
show("first", keys.next());
show("rest", [...keys]);
show("ended", [keys.next(), [...keys], Array.from(keys)]);
const values = letters.values();
show("all", Array.from(values));
show("after all", [values.next(), Array.from(values)]);
const both = numbers.values();
const [one, two] = both;
show("taken", [one, two, both.next(), [...both]]);
for (const x of letters.keys()) { show("left at", x); break; }
const left = letters.keys(), units = "abc"[Symbol.iterator](), places = [7, 8, 9].entries();
for (const x of left) break;
for (const x of units) break;
for (const [i, x] of places) if (i === 1) break;
show("left", [[...left], [...units], [...places]]);
const growing = new Set([1]);
const over = growing.values();
growing.add(2);
show("grown", [...over]);
growing.add(3);
show("ended for good", [...over]);

// Entries that were removed leave no trace in copies.
const gone = new Set([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
for (const n of [1, 5, 6, 12]) gone.delete(n);
const copy = new Set(gone);
copy.add(5);
gone.add(1);
show("copies", [[...gone], [...copy], gone.size, copy.size, copy.has(1), copy.has(11), copy.has(5)]);
const many = new Map(Array.from({ length: 40 }, (_, i) => [i * 3, "v" + i]));
const twin = new Map(many);
twin.set(0, "other"); twin.delete(3); twin.set("x", many);
show("maps", [many.get(0), many.get(3), many.size, twin.get(0), twin.get(3), twin.size, twin.get(117), twin.get("x") === many]);
const empty = new Map(new Map());
empty.set(1, 2);
show("empty", [[...empty], [...new Set(new Set())]]);

// Whatever iterates gives entries, and later ones win.
function* pairs() { yield ["k", 1]; yield ["l", 2]; yield ["k", 3]; }
show("made of", [
    [...new Map(pairs())], [...new Map([["k", 1], ["k", 2]])], [...new Set("hello")], [...new Set(new Map([[1, 2]]))].length,
    [...new Map(new Set([[1, 2], [3, 4]]))], [...new Set(letters.keys())], [...new Map(letters.entries())], [...new Set([1, 2, 3].values())],
    [...new Map([[1, 2, 3], { 0: "zero", 1: "one" }, [4, 5]])], [...new Set(new Uint8Array([1, 1, 2]))],
]);
show("short pairs", [...new Map([["only"], [], ["x", undefined]])].map(([k, v]) => [String(k), String(v)]));
const sparse = [1, , 1, , 2];
show("holes", [[...new Set(sparse)].map(String), new Set(sparse).size]);
const objects = [{}, {}, {}];
const held = new Set([...objects, objects[0], letters, letters, show]);
show("objects", [held.size, held.has(objects[1]), held.has({}), [...held].indexOf(letters)]);
const zero = [...new Set([-0, 0, NaN, 0 / 0, 1e300, 1n, 1, "1"])];
show("numbers", [zero.length, Object.is(zero[0], 0), zero.map(String)]);
show("words", [...new Set("the cat and the dog and the bird".split(" "))]);
show("names", [...new Set(["size", "add", "has", "constructor", "size", "toString"])]);

show("nothing", [thrown(() => new Set(5)), thrown(() => new Map([1])), thrown(() => new Map([[1, 2], "ab"])), thrown(() => new Set({})), new Set(null).size, new Map(undefined).size]);

// What a collection or its class does by itself comes first.
const own = new Set([1, 2, 3]);
own[Symbol.iterator] = function* () { yield "own"; };
show("own steps", [[...own], Array.from(own), [...new Set(own)], own.size]);
own.size2 = 7;
show("fields", [own.size2, new Set(own).size2 === undefined]);
class Odd extends Set {
    get size() { return -1; }
    twice() { return [...this].map(x => x * 2); }
}
const odd = new Odd([1, 2, 2]);
show("class", [[...odd], odd.size, [...new Set(odd)], odd.has(2), odd.twice()]);
class Counted extends Map { *[Symbol.iterator]() { yield ["counted", super.size]; } }
const counted = new Counted([["p", 1], ["q", 2]]);
show("class of maps", [[...counted], [...new Map(counted)], [...counted.keys()], counted.size]);

// `next` answers with an object that has nothing else and is new each time.
const steps = numbers.values(), first = steps.next(), second = steps.next();
first.extra = 1;
show("steps", [Object.keys(first), Object.keys(second), first !== second, steps.next(), steps.next()]);
function* made() { const got = yield 1; return got; }
const g = made();
show("generator", [g.next(), g.next("end"), g.next()]);
Object.defineProperty(Object.prototype, "done", { set() { console.log("set"); }, configurable: true });
show("no setters", numbers.values().next().done);
delete Object.prototype.done;

// Sizes where other things have one, too.
const sized = [letters, numbers, { size: "own" }, [1, 2], "text", { get size() { return "got"; } }, new Map()];
for (let round = 0; round < 3; round++) show("size " + round, sized.map(x => String(x.size)));
let total = 0;
for (let i = 0; i < 200; i++) { const s = new Set([i, i + 1, i % 3]); total += s.size; s.delete(i); total += s.size * 100; s.clear(); total += s.size; }
show("total", total);

// A new way for all of them.
const step = Set.prototype[Symbol.iterator];
Set.prototype[Symbol.iterator] = function* () { yield "replaced"; };
show("replaced", [[...numbers], Array.from(numbers), [...new Set(numbers)], list(numbers), [...letters.keys()]]);
Set.prototype[Symbol.iterator] = step;
show("restored", [[...numbers], [...new Set(numbers)]]);
