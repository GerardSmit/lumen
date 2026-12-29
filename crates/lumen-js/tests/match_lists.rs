//! Lists of the matches of a text: `[...text.matchAll(r)]`, also where a program has changed what that calls.

#[path = "support/tiers.rs"]
mod tiers;

const EXPECTED: &str = r##"spread: [["a1",0,3,true,null],["b22",3,3,true,null],["c333",7,3,true,null],["d4444",12,3,true,null]]
named: [["a1",0,3,true,{"letter":"a","digits":"1"}],["b22",3,3,true,{"letter":"b","digits":"22"}],["c333",7,3,true,{"letter":"c","digits":"333"}],["d4444",12,3,true,{"letter":"d","digits":"4444"}]]
behind: 13
twice: [4,0,true]
partly: [["333",8,1,true,null],["4444",13,1,true,null]]
from: [[["2",5,1,true,null],["333",8,1,true,null],["4444",13,1,true,null]],5]
once: [["1",1,1,true,null]]
sticky: [["1",0,1,false,null],["1",1,1,false,null],["2",2,1,false,null]]
empty: [0,1,2,3]
wide: [0,2,3,5]
none: []
kept: [2,7,"333"]
long: "lorem0,ipsum6,dolor12,sit18,amet22,consectetur28,adipiscing40,elit51"
ends: ["1","22"]
array from: ["1","22","333","4444"]
argument: 4444
own next: 0
own iterator: [1,2]
own exec: 4
changed next: [4,200]
restored next: [4,200]
changed iterator: 1
restored iterator: 4
changed exec: [4,200]
restored exec: [4,0]
other prototype: 0"##;

#[test]
fn matches_are_listed_like_the_iterator_gives_them() {
    tiers::check(
        r##"(() => {
  const out = [];
  const show = (name, f) => { let r; try { r = f(); } catch (e) { r = e.constructor.name; } out.push(name + ": " + JSON.stringify(r)); };
  const text = "a1 b22 c333 d4444";
  const plain = (l) => l.map((m) => [m[0], m.index, m.length, m.input === text, m.groups === undefined ? null : { ...m.groups }]);
  const all = () => {
    show("spread", () => plain([...text.matchAll(/([a-z])(\d+)/g)]));
    show("named", () => plain([...text.matchAll(/(?<letter>[a-z])(?<digits>\d+)/g)]));
    show("behind", () => [0, "x", ...text.matchAll(/\d/g), "y"].length);
    show("twice", () => { const i = text.matchAll(/\d+/g); return [[...i].length, [...i].length, i.next().done]; });
    show("partly", () => { const i = text.matchAll(/\d+/g); i.next(); i.next(); return plain([...i]); });
    show("from", () => { const r = /\d+/g; r.lastIndex = 5; const l = plain([...text.matchAll(r)]); return [l, r.lastIndex]; });
    show("once", () => plain([...RegExp.prototype[Symbol.matchAll].call(/\d+/, text)]));
    show("sticky", () => plain([..."112a3".matchAll(/\d/gy)].map((m) => m)));
    show("empty", () => [..."abc".matchAll(/x*/g)].map((m) => m.index));
    show("wide", () => [..."\u{1F600}a\u{1F600}".matchAll(/(?:)/gu)].map((m) => m.index));
    show("none", () => [...text.matchAll(/zz/g)]);
    show("kept", () => { const m = [...text.matchAll(/\d+/g)]; m[0].push("more"); m[1].index = 7; return [m[0].length, m[1].index, m[2][0]]; });
    show("long", () => [..."lorem ipsum dolor sit amet, consectetur adipiscing elit".matchAll(/\w+/g)].map((m) => m[0] + m.index).join());
    show("ends", () => { const [a, b] = text.matchAll(/\d+/g); return [a[0], b[0]]; });
    show("array from", () => Array.from(text.matchAll(/\d+/g), (m) => m[0]));
    show("argument", () => Math.max(...text.matchAll(/\d+/g)));
  };
  for (let i = 0; i < 40; i++) { out.length = 0; all(); }
  const own = () => { const i = text.matchAll(/\d+/g); i.next = () => ({ done: true }); return [...i].length; };
  const ownIterator = () => { const i = text.matchAll(/\d+/g); i[Symbol.iterator] = function* () { yield 1; yield 2; }; return [...i]; };
  const ownExec = () => { const r = /\d+/g; let n = 0; r.exec = () => n++ < 2 ? ["x", n] : null; return [...text.matchAll(r)].length; };
  for (let i = 0; i < 40; i++) { own(); ownIterator(); ownExec(); }
  show("own next", own); show("own iterator", ownIterator); show("own exec", ownExec);
  const proto = Object.getPrototypeOf(text.matchAll(/\d/g)), next = proto.next, exec = RegExp.prototype.exec;
  const count = () => { let l; for (let i = 0; i < 40; i++) l = [...text.matchAll(/\d+/g)]; return l.length; };
  let calls = 0;
  proto.next = function () { calls++; return next.call(this); };
  show("changed next", () => [count(), calls]);
  proto.next = next;
  show("restored next", () => [count(), calls]);
  proto[Symbol.iterator] = function* () { yield "own"; };
  show("changed iterator", count);
  delete proto[Symbol.iterator];
  show("restored iterator", count);
  RegExp.prototype.exec = function (t) { calls++; return exec.call(this, t); };
  calls = 0; show("changed exec", () => [count(), calls]);
  RegExp.prototype.exec = exec; calls = 0;
  show("restored exec", () => [count(), calls]);
  const moved = text.matchAll(/\d+/g); Object.setPrototypeOf(moved, { __proto__: proto, next: () => ({ done: true }) });
  show("other prototype", () => [...moved].length);
  return out.join("\n");
})()
"##,
        EXPECTED,
    );
}
