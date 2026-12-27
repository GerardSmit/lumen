//! Functions that use their list of arguments, in code that makes none.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

/// The first surplus arguments can be in the slots that receive the rest array and `arguments`.
#[test]
fn rest_arrays_own_the_surplus_arguments() {
    check(
        r#"
        function pack(a, b = 7, ...tail) { return [a, b, tail]; }
        function both(x, ...tail) {
            const first = tail[0];
            tail[0] = 9;
            arguments[2] = 10;
            return [first === arguments[1], tail[1], arguments[2], arguments.length];
        }
        function Box(first, ...tail) { this.tail = tail; }
        function* later(first, ...tail) { yield tail; }
        const o = {n: 6}, f = (...tail) => () => tail;
        const kept = f(o, "old"), more = later(0, o, 4);
        let last, short, empty, many, copied, box;
        for (let k = 0; k < 800; k++) {
            last = pack(1, undefined, o, "s", 3);
            short = pack(k);
            empty = pack(1, 2);
            many = pack(0, 0, o, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, o);
            copied = both(0, o, 3);
            box = new Box(0, o, k);
        }
        const t = last[2], r = many[2], suspended = more.next().value;
        t[0].n++;
        short[2].push(5);
        [last[1], t.length, t[1], t[2], short[1], short[2], empty[2].length,
         r.length, r[0] === r[15], r[14], copied, box.tail[0] === o, box.tail[1],
         kept()[0].n, kept()[1], suspended[0] === o, suspended[1]].join("|")
        "#,
        "7|3|s|3|7|5|0|16|true|14|true,3,10,3|true|799|7|old|true|4",
    );
}

#[test]
fn moved_arguments_survive_collection_and_reflection_after_warmup() {
    check(
        r#"
        function read() { return pack.arguments; }
        function pack(probe, ...tail) {
            if (!probe) return tail;
            const saved = tail[0];
            tail[0] = null;
            $262.gc();
            const seen = read();
            return [seen.length, seen[1] === saved, seen[2], tail[0] === null];
        }
        function Box(...tail) { this.items = tail; }
        function* delayed(...tail) { yield tail[0].n; return tail[1].n; }
        function exercise(probe, n) { return pack(probe, {n}, "abc"); }
        let kept, box;
        for (let k = 0; k < 900; k++) {
            kept = exercise(false, k);
            box = new Box({n:k}, "tail");
        }
        const suspended = delayed({n:3}, {n:4});
        $262.gc();
        const first = suspended.next().value;
        const observed = exercise(true, 5);
        $262.gc();
        [kept[0].n, kept[1], box.items[0].n, box.items[1], first,
         suspended.next().value, observed, exercise(true, 8), pack.arguments === null].join("|")
        "#,
        "899|abc|899|tail|3|4|3,true,abc,true|3,true,abc,true|true",
    );
}

/// `f.arguments` and `f.caller` tell of a call that is running, also in code that made no frame of it.
#[test]
fn a_function_that_others_ask_for_its_arguments() {
    check(
        "function g() { return f.arguments.length + f.arguments[0]; } function f(a) { return g(); }
         function h() { return k.caller === outer ? 1 : 0; } function k(a) { return h(); } function outer(n) { let t = 0; for (let i = 0; i < n; i++) t += k(i); return t; }
         function p() { return q.arguments.length * 1000 + q.arguments[1]; } function q() { let u = arguments.length; return p() + u; }
         let s = 0; for (let i = 0; i < 3000; i++) s += f(i, 1, 2);
         let w = 0; for (let i = 0; i < 3000; i++) w += q(i, i & 7, 2);
         [s, outer(3000), w, f.arguments, k.caller].join()",
        "4507500,3000,9019500,,",
    );
}

/// Nothing did before.
#[test]
fn a_function_is_asked_after_it_was_compiled() {
    check(
        "function f(a) { return g(a); } let asks = false;
         function g(a) { return asks ? f.arguments.length * 100 + f.arguments[0] : a; }
         let s = 0; for (let i = 0; i < 4000; i++) s += f(i & 3, 1); asks = true; for (let i = 0; i < 10; i++) s += f(i & 3, 1); asks = false; for (let i = 0; i < 4000; i++) s += f(1);
         String(s)",
        "12013",
    );
}

/// Made once, made anew for each turn, with rest parameters, with parts read, passed on and kept.
#[test]
fn functions_of_all_their_arguments() {
    check(
        "function total() { let s = 0; for (let i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
         function rest(...all) { let s = 0; for (const v of all) s += v; return s; }
         function after(a, ...all) { return a + all.length * 10 + (all[1] === undefined ? 0 : all[1]); }
         function on() { return total.apply(this, arguments); }
         function spread(...all) { return total(...all); }
         function kept() { return arguments; } function listed() { return Array.prototype.slice.call(arguments, 1).join('-'); }
         function deep(n) { return n === 0 ? arguments.length : deep(n - 1, 1, 2) + arguments.length; }
         function anew(n) { let s = 0; for (let i = 0; i < n; i++) { const f = function () { return arguments.length + arguments[0] + i; }; const r = (...a) => a.length * 2 + a[0]; s += f(i, 1) + r(i, 2, 3); } return s; }
         function named(n) { let s = 0; for (let i = 0; i < n; i++) s += (function (x) { return x === 0 ? arguments.length : arguments.callee(x - 1, 0); })(3); return s; }
         function past(a) { return String(arguments[1]) + arguments[-1] + arguments['0'] + arguments[a]; }
         let out; for (let i = 0; i < 1500; i++) out = [total(1, 2, 3), total(), rest(1, 2), rest(), after(1), after(1, 2, 3), on(4, 5), spread(1, 2, 3, 4), kept(7, 8)[1], kept(1, 2, 3).length, listed(1, 2, 3), deep(3), past(0), past(1, 5)];
         out.join() + ' ' + anew(2000) + ' ' + named(300)",
        "6,0,3,0,1,24,9,10,8,3,2-3,10,undefinedundefined00,5undefined15 6013000 600",
    );
}

/// Code for one kind of value meets another: the frame it goes on in has the list.
#[test]
fn leaving_a_function_of_all_its_arguments_in_the_middle() {
    check(
        "function mix() { let s = arguments[0]; for (let i = 1; i < arguments.length; i++) s = s + arguments[i]; return s + arguments.length; }
         function rest(...a) { let s = a[0]; for (let i = 1; i < a.length; i++) s = s + a[i]; a.push(s); return a.length + ':' + s; }
         function thrown() { try { if (arguments[1] === 'bad') throw arguments[0]; return arguments[1]; } catch (e) { return e + arguments.length; } }
         let n = 0; for (let i = 0; i < 4000; i++) { n += mix(i, 1, 2); rest(i, 1); thrown(1, 2); }
         [n, mix('a', 1, 2), mix(1, 'b'), mix(1.5, 2.5), mix(1n + 1n + '', null), mix(), rest('x', 'y', 'z'), rest(), rest({}, 1), thrown(5, 'bad', 0), thrown(1)].join()",
        "8022000,a123,1b2,6,2null2,NaN,4:xyz,1:undefined,3:[object Object]1,8,",
    );
}

/// Through `call`, `apply`, `bind` and `Reflect.apply`, with lists that are made for it.
#[test]
fn native_functions_called_on_lists() {
    check(
        "const max = (...a) => Math.max(...a); const bound = Math.max.bind(null, 3); const slice = Function.prototype.call.bind(Array.prototype.slice);
         function applied() { return Math.max.apply(null, arguments); } function like() { return String.fromCharCode.apply(null, { length: 2, 0: 65, 1: 66 }); }
         let out; for (let i = 0; i < 1000; i++) out = [max(1, 9, 4), bound(1), bound(7), slice([1, 2, 3], 1).join('.'), applied(4, 5), applied(), like(), Reflect.apply(Math.min, null, [3, 2]), [].concat.apply([], [[1], [2, 3]]).length, 'a-b'.split.call('c-d', '-').length].join();
         out",
        "9,3,7,2.3,5,-Infinity,AB,2,3,2",
    );
}
