//! What code does before it is compiled: the ways of the interpreter that make no calls, and where they end.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

#[test]
fn field_values_can_change_after_an_inlined_read_warms_up() {
    check(
        "(() => {
             function read(o) { return o.value; }
             const obj = { value: 3 };
             let total = 0, calls = 0;
             for (let i = 0; i < 2048; ++i) total += read(obj);
             obj.value = 'changed';
             let text = read(obj);
             Object.defineProperty(obj, 'value', { configurable: true, get() {
                 calls += 1;
                 return this.other;
             } });
             obj.other = 5;
             for (let i = 0; i < 1024; ++i) total += read(obj);
             delete obj.value;
             return [total, calls, text, read(obj) === undefined].join();
         })()",
        "11264,1024,changed,true",
    );
}

#[test]
fn lengths_follow_what_is_defined() {
    check(
        "(() => {
             const n = (v) => v.length, out = [];
             const list = [1, 2, 3], view = new Float32Array(5);
             for (let k = 0; k < 3; k++) out.push(n(list), n(view), n('ab'), n({ length: 7 }));
             list.push(4);
             list.name = 'x';
             out.push(n(list));
             list.length = 1;
             out.push(n(list));
             Object.defineProperty(view, 'length', { value: 9 });
             out.push(n(view));
             class Odd extends Uint8Array { get length() { return -1; } }
             const odd = new Odd(4);
             out.push(n(odd), n(odd));
             const plain = new Uint8Array(6);
             out.push(n(plain));
             Object.defineProperty(Uint8Array.prototype, 'length', { value: 'own', configurable: true });
             out.push(n(plain), n(new Uint8Array(2)));
             delete Uint8Array.prototype.length;
             out.push(n(plain));
             return out.join();
         })()",
        "3,5,2,7,3,5,2,7,3,5,2,7,4,1,9,-1,-1,6,own,own,6",
    );
}

#[test]
fn elements_of_every_view_read_as_numbers() {
    check(
        "(() => {
             const get = (v, k) => v[k], out = [];
             for (const Kind of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array]) {
                 const v = new Kind(3);
                 v[0] = -1; v[1] = 1.5;
                 let last;
                 for (let k = 0; k < 4; k++) last = [get(v, 0), get(v, 1), get(v, 2), get(v, 3), get(v, 0.5), get(v, -1)];
                 out.push(last.map(String).join(' '));
             }
             return out.join();
         })()",
        "-1 1 0 undefined undefined undefined,255 1 0 undefined undefined undefined,0 2 0 undefined undefined undefined,\
         -1 1 0 undefined undefined undefined,65535 1 0 undefined undefined undefined,-1 1 0 undefined undefined undefined,\
         4294967295 1 0 undefined undefined undefined,-1 1.5 0 undefined undefined undefined,-1 1.5 0 undefined undefined undefined",
    );
}

#[test]
fn registers_give_up_and_share_objects() {
    check(
        "(() => {
             const make = (k) => ({ k, next: null });
             let head = null, same = 0;
             for (let k = 0; k < 40; k++) {
                 let one = make(k), two = one;
                 one.next = head;
                 head = two;
                 one = null;
                 two = head;
                 if (two === head) same++;
                 if (two === head.next) same += 100;
             }
             let sum = 0;
             for (let at = head; at; at = at.next) sum += at.k;
             return same + ' ' + sum;
         })()",
        "40 780",
    );
}

#[test]
fn variables_are_checked_before_they_are_set() {
    check(
        "(() => {
             const out = [];
             const f = (early) => {
                 const read = () => value;
                 if (early) { try { read(); } catch (e) { return e.name; } }
                 let value = { a: 1 };
                 return read().a;
             };
             for (let k = 0; k < 4; k++) out.push(f(k % 2 === 1));
             class P { #x = 1; static has(o) { return o.#x; } bump() { return ++this.#x; } }
             const p = new P();
             for (let k = 0; k < 3; k++) out.push(p.bump());
             try { P.has({}); } catch (e) { out.push(e.name); }
             return out.join();
         })()",
        "1,ReferenceError,1,ReferenceError,2,3,4,TypeError",
    );
}

#[test]
fn globals_are_read_as_they_are_now() {
    check(
        "globalThis.shown = 1;
         (() => {
             const get = () => shown, out = [];
             for (let k = 0; k < 3; k++) out.push(get());
             globalThis.shown = 2;
             out.push(get());
             globalThis.added = 0;
             out.push(get());
             let calls = 0;
             Object.defineProperty(globalThis, 'shown', { get() { return ++calls * 10; }, configurable: true });
             out.push(get(), get());
             delete globalThis.shown;
             try { get(); } catch (e) { out.push(e.name); }
             return out.join();
         })()",
        "1,1,1,2,2,10,20,ReferenceError",
    );
}

#[test]
fn calls_keep_the_receiver_and_run_once_as_entries_change() {
    check(
        "(() => {
             let calls = 0, caught = 0, bad = 0;
             function read(x, y) {
                 calls++;
                 if (x < 0) throw this;
                 return this.base + x + (y === undefined ? 0 : y);
             }
             const a = { base: 7, read }, b = { tag: true, base: 13, read };
             for (let i = 0; i < 5000; i++) {
                 const obj = i < 3500 ? a : b;
                 if (obj.read(i) !== obj.base + i) bad++;
                 if (obj.read(i, 2, 1) !== obj.base + i + 2) bad++;
                 obj.read(i);
                 if (i % 50 === 49) {
                     try { obj.read(-1); }
                     catch (e) { if (e === obj) caught++; }
                 }
             }
             return [calls, caught, bad].join();
         })()",
        "15100,100,0",
    );
}

#[test]
fn direct_calls_can_grow_a_long_loop_and_resume_after_a_callback() {
    check(
        "(() => {
             let calls = 0;
             function apply(x, count, update) {
                 calls++;
                 for (let i = 0; i < count; ++i) {
                     if (i === 40000) x = update(x);
                     x += i & 1;
                 }
                 return x;
             }
             let sum = 0;
             for (let i = 0; i < 25000; ++i) sum = apply(sum, 2, null);
             sum = apply(sum, 120000, x => x * 2);
             sum = apply(sum, 2, null);
             return [calls, sum].join();
         })()",
        "25002,130001",
    );
}

#[test]
fn loops_without_an_entry_go_on() {
    check(
        "(() => {
             function work(n, late) {
                 let a = 0;
                 for (let i = 0; i < n; i++) a += i % 3;
                 if (late) {
                     for (let i = 0; i < n; i++) {
                         for (let j = 0; j < 5; j++) a += j;
                         a -= i & 1;
                     }
                 }
                 return a;
             }
             let sum = 0;
             for (let k = 0; k < 6; k++) sum += work(3000, k > 2);
             return sum;
         })()",
        "103500",
    );
}
