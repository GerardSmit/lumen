const attempt = (name, f) => { try { console.log(name + " " + f()); } catch (e) { console.log(name + " " + e.name); } };
const walked = o => { const out = []; for (const k in o) out.push(k); return out.join(); };
{
  const s = { a: 1, b: 2 };
  const t = { set a(v) { Object.defineProperty(s, "b", { enumerable: false }); } };
  Object.assign(t, s);
  console.log(t.b, Object.keys(t).join());
}
{
  const s = { get a() { Object.defineProperty(this, "b", { enumerable: false }); return 1; }, b: 2, c: 3 };
  console.log(JSON.stringify({ ...s }), JSON.stringify(Object.assign({ z: 1 }, s)));
}
{
  const s = { first: 1, aNameThatIsLong: 2 };
  const t = { set first(v) { Object.defineProperty(s, ["aName", "ThatIsLong"].join(""), { enumerable: false }); } };
  console.log(Object.keys(Object.assign(t, s)).join(), Object.keys({ ...s }).join());
}
for (const made of [new Map(), new Set(), new Map([[1, 2]])]) {
  made.x = 1;
  const o = Object.create(made); o.a = 1;
  console.log(walked(o), walked(o));
}
class Boxy { constructor() { this.k = 1; } }
for (const proto of [new Boxy(), Object.assign(() => 1, { f: 1 }), new String("ab")]) {
  const o = Object.create(proto); o.a = 1;
  console.log(walked(o), walked(o));
}
attempt("function prototype", () => String(Function.prototype).startsWith("function"));
attempt("array prototype", () => String(Array.prototype) + "|" + Array.prototype);
attempt("object prototype", () => String(Object.prototype));
attempt("string prototype", () => String(String.prototype) + "|");
attempt("silent proxy", () => String(new Proxy({}, { get() { return undefined; } })));
attempt("proxy", () => String(new Proxy({}, { get(t, k) { return k === "toString" ? () => "answer" : undefined; } })));
attempt("numbers", () => [Number(Array.prototype), +new Date(5), `${[1, [2, 3]]}`].join());
attempt("added", () => [Function.prototype + "", String.prototype + "|", String.prototype.trim(), String.prototype.concat("a"), "b".concat("c")].join().replace(/\s+/g, " ").length > 5);
