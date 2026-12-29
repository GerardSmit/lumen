// What `prototype` holds when it is no object, and names that look like those the engine makes for itself.
function F() {}
class A { constructor() { this.target = new.target; } }
class B extends A {}
function shown(object, first, name) {
  const proto = Object.getPrototypeOf(object);
  return proto === Object.prototype ? "Object.prototype" : proto === first ? name : "other";
}
const own = { hello() { return "hello"; } };
for (const given of [1, null, "text", own]) {
  F.prototype = given;
  const made = new F();
  console.log(shown(made, own, "own") + " " + String(made instanceof Object) + " " + typeof made.hello);
  for (const C of [A, B, F]) {
    const other = Reflect.construct(C, [], F);
    console.log(shown(other, own, "own") + " " + String(C === F || other.target === F));
  }
}
F.prototype = own;
console.log(String(new F() instanceof F) + " " + new F().hello());

const names = {};
names["\0#mark"] = 1;
names["#\0mark"] = 2;
names["#mark"] = 3;
const literal = { "\0#mark": 4, "#mark": 5 };
console.log([names["\0#mark"], names["#\0mark"], names["#mark"], literal["\0#mark"], literal["#mark"]].join(" "));
console.log(String("\0#mark" in names) + " " + String(delete names["\0#mark"]) + " " + String("\0#mark" in names));
class Marked {
  #mark = 6;
  static of(o) { return #mark in o ? o.#mark : "none"; }
}
const marked = new Marked();
marked["\0#mark"] = 7;
marked["#mark"] = 8;
console.log([Marked.of(marked), Marked.of(names), marked["\0#mark"], marked["#mark"]].join(" "));
class Parent {}
class Child extends Parent {}
console.log(Object.getOwnPropertyNames(Child).sort().join(" ") + " " + JSON.stringify({ ...Child }));
console.log(String(Reflect.ownKeys(Child).length) + " " + String(Object.getOwnPropertySymbols(Child).length));
console.log(String(Object.keys(Object.assign({}, Child)).length) + " " + String(new Child() instanceof Parent));
