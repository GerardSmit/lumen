function result(i, limit, other) {
    if (i === limit) return {done: true};
    return {value: i === 1 ? other : i + 1, done: false};
}
function advance(it) {
    const r = result(it.at++, it.limit, it.other);
    return r;
}
function next() { return advance(this); }
function make(other) {
    return {at: 0, limit: 3, other, next, closed: 0,
            [Symbol.iterator]() { return this; },
            return() { this.closed++; return {}; }};
}
function sum(it) {
    let s = 0;
    for (const x of it) s += x;
    return s;
}
function read(it, publish) {
    const r = next.call(it);
    if (r.done) return publish ? r : -1;
    return publish ? r : r.value;
}
let total = 0;
for (let i = 0; i < 600; i++) {
    total += sum(make(2));
    const it = make(2);
    for (let k = 0; k < 4; k++) total += read(it, false);
}
const out = [total];
// The second value changes the method and makes the numeric guard fail.
// The loop must keep the original method, and advance exactly once.
let calls = 0;
const it = make({ valueOf() {
    ++calls;
    it.next = () => { throw "new method"; };
    return 40;
} });
out.push(sum(it), it.at, calls);
const bad = make({ valueOf() { throw "bad"; } });
try { sum(bad); } catch (e) { out.push(e, bad.at, bad.closed); }
const visible = make(2);
const first = read(visible, true);
visible.at = visible.limit;
const last = read(visible, true);
out.push(Object.keys(first), first.value, first.done, Object.keys(last), last.done, visible.at);

let log = "";
function wrap(it) { return it.get(); }
const getters = make(2);
getters.get = function () {
    const k = this.at++;
    return {
        get done() { log += "d"; return k === 2; },
        get value() { log += "v"; return k + 1; }
    };
};
getters.next = function () { return wrap(this); };
out.push(sum(getters), log, getters.at);
out.join("|")
