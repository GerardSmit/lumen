// The host checks after every program that nothing was left behind. These are the ways out of a loop, a call and a
// method in place that let go of a value another part of the compiled code put there.
function Counted(n) { this.n = new.target === Counted ? n : -n; }
let total = 0;
for (let k = 0; k < 4; k++) total += new Counted(k).n;
console.log(total);

// A register holds a list, and a method in its place fails to give a number there.
let out = "";
for (let i = 0; i < 6; i++) {
  out += [1, 2, 3].concat(i).length + "ab".indexOf("b");
  if (i === 3) String.prototype.indexOf = function (v) { return "i" + v; };
}
console.log(out);

// An exception in the register of a counter, in loops that a handler continues.
let caught = 0;
for (const b of [1, 2]) for (let i = 0; i < 2; i++) { try { throw { b }; } catch (e) { caught += e.b; } }
for (const b of [3, 4]) for (let i = 0; i < 2; i++) { try { throw { b }; } catch (e) { caught += e.b; } }
console.log(caught);

// A list step whose value is compared at once, with something looked up in between.
globalThis.wanted = { name: "wanted" };
function found(list) { for (const c of list) if (c === globalThis.wanted) return c.name; return "none"; }
console.log(found([{}, wanted, {}]), found([{}, {}]), found([]));
