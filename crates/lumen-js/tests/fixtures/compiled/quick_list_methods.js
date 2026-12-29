const show = (name, value) => console.log(name + ': ' + value);
const text = v => {
    if (Array.isArray(v)) { const out = []; for (let i = 0; i < v.length; i++) out.push(text(v[i])); return '[' + out.join(' ') + ']'; }
    return Object.is(v, -0) ? '-0' : typeof v === 'string' ? '"' + v + '"' : v !== null && typeof v === 'object' ? '{}' : String(v);
};
const attempt = f => { try { return text(f()); } catch (e) { return e.constructor.name; } };
// Each test runs often enough for what a call site keeps to be used.
const often = (name, f) => { let last; for (let i = 0; i < 6; i++) { const now = attempt(f); if (now !== last) show(name, last = now); } };

class Mine extends Array { slice(a, b) { return 'own ' + a + ' ' + b; } }
const object = {};
const long = Array.from({ length: 200 }, (_, i) => i % 3 === 0 ? 'item number ' + i : i);
const makers = {
    empty: () => [],
    one: () => [1],
    few: () => [3, 'b', object, null, undefined, NaN, -0],
    long: () => long.slice(),
    mixed: () => [1, 1.5, '1', true, 1n, [1]],
    text: () => 'a text with some b',
    mine: () => new Mine(1, 2, 3),
};
const positions = [undefined, 0, 1, -1, 2.7, -2.7, NaN, Infinity, -Infinity, 1e20, null, '2', true];
for (const name in makers) {
    const make = makers[name];
    for (const from of positions) {
        often(name + ' from ' + text(from), () => { const v = make().slice(from); return [v.length, v[0], v[v.length - 1]]; });
        for (const to of [undefined, 0, 2, -1, NaN, 1000]) {
            often(name + ' ' + text(from) + ' ' + text(to), () => { const v = make().slice(from, to); return [v.length, v[0], v[v.length - 1]]; });
        }
    }
    for (const item of [1, '1', 'b', object, {}, null, undefined, NaN, 0, -0, 1.5, true, 1n, 'item number 3']) {
        often(name + ' indexOf ' + text(item), () => make().indexOf(item));
        often(name + ' includes ' + text(item), () => make().includes(item));
    }
    often(name + ' concat', () => { const v = make(); const w = v.concat([9, 8]); return [v.length, w.length, w[w.length - 1]]; });
    often(name + ' concat value', () => { const w = make().concat(5); return [w.length, w[w.length - 1]]; });
    often(name + ' concat itself', () => { const v = make(); const w = v.concat(v); return [v.length, w.length, w[v.length]]; });
    often(name + ' reverse', () => { const v = make(); const w = v.reverse(); return [v === w, v[0], v[v.length - 1], v.length]; });
    often(name + ' reverse unused', () => { const v = make(); v.reverse(); return [v[0], v.length]; });
    often(name + ' shift', () => { const v = make(); const w = v.shift(); return [w, v.length, v[0]]; });
    often(name + ' shift unused', () => { const v = make(); v.shift(); v.shift(); return [v.length, v[0]]; });
    often(name + ' shift all', () => { const v = make(); let n = 0; while (v.length) { v.shift(); n++; } return [n, v.length, v.shift()]; });
}
often('frozen shift', () => Object.freeze([1, 2]).shift());
often('frozen reverse', () => Object.freeze([1, 2]).reverse());
often('frozen slice', () => Object.freeze([1, 2]).slice(1));
often('frozen concat', () => Object.freeze([1, 2]).concat(3));
often('same variable', () => { let v = [1, 2, 3, 4]; v = v.slice(1); v = v.concat(v); v = v.reverse(); v = v.shift(); return v; });
often('copy apart', () => { const v = [[1], [2]]; const w = v.slice(); w[0] = 5; w[1].push(3); return [text(v), text(w)]; });
often('object position', () => [1, 2, 3].slice({ valueOf() { return 1; } }));
often('throwing position', () => [1, 2, 3].slice({ valueOf() { throw new RangeError(); } }));
often('position that changes the list', () => { const v = [1, 2, 3]; return v.slice({ valueOf() { v.length = 1; return 0; } }).length; });
often('own method', () => { const v = [1, 2]; v.shift = () => 'mine'; return [v.shift(), v.length]; });
often('not callable', () => { const v = [1, 2]; v.reverse = 1; return v.reverse(); });
often('missing', () => { const v = { length: 2 }; return v.slice(1); });
often('nothing', () => { const v = undefined; return v.indexOf(1); });

// Loops that read and write a list by position between such methods.
const numbers = n => Array.from({ length: n }, (_, i) => i);
const loops = {
    shifting(v) { let n = 0; for (let i = 0; i < v.length; i++) { n += v[i] * v.shift(); } return n + v.length; },
    turning(v) { let n = 0; for (let i = 0; i < v.length; i++) { v[i] += 1; v.reverse(); n = n * 3 % 1009 + v[i]; } return n; },
    lending(v) { let n = 0; for (let i = 0; i < v.length; i++) { const w = v.slice(); v[i] = -5; n = n * 3 % 1009 + w[i] - v[i]; } return n; },
    joining(v) { let n = 0; for (let i = 0; i < v.length; i++) { const w = v.concat(v); v[i] = -5; n = n * 3 % 1009 + w[i] + w[i + v.length]; } return n; },
    given(v, u) { let n = 0; for (let i = 0; i < v.length; i++) { const w = u.concat(v); v[i] = 'x' + i; n += w.length + (w[u.length + i] === 'x' + i ? 1000 : 0); } return n; },
    texts(v) { v = v.map(i => 'text ' + i); let n = 0; for (let i = 0; i < v.length; i++) { const w = v.slice(0); v[i] = v[i] + '!'; n += w[i].length; v.reverse(); } return n; },
    aliased(v) { const u = v; let n = 0; for (let i = 0; i < v.length; i++) { u.shift(); n += v.length + (v[i] ?? 0); } return n; },
    emptied(v) { let n = 0; while (v.length) { n = n * 3 % 1009 + v[0]; v.shift(); } return n; },
    queue(v) { let n = 0; for (let i = 0; i < 500; i++) { v.push(v.shift() + 1); n = (n * 3 + v[i % v.length]) % 1009; } return n; },
};
for (const name in loops) for (const n of [0, 1, 5, 16, 17, 100, 300]) often('loop ' + name + ' ' + n, () => loops[name](numbers(n), [1, 2]));

// Lists and objects kept in variables of the program, which functions replace.
let kept, held = { n: 0 }, count = 0;
const replace = i => { kept = [i, 'text ' + i]; held = { n: i, before: held.n }; count += kept.length; };
for (let i = 0; i < 1000; i++) replace(i);
show('kept', text(kept) + ' ' + held.n + ' ' + held.before + ' ' + count);
const itself = () => { kept = kept; held = held; };
for (let i = 0; i < 10; i++) itself();
show('itself', text(kept) + ' ' + held.n);
often('too early', () => { later = [1]; });
let later = 1;
often('later', () => { later = [later]; return later.length; });
show('later', later[0][0][0][0][0][0]);
const fixed = [1];
often('constant', () => { fixed = [2]; });
show('constant', text(fixed));
undeclared = [1, 2];
often('undeclared', () => { undeclared = undeclared.concat(3).slice(1); return undeclared; });
globalThis.shared = [7];
often('shared', () => { shared = [shared[0] + 1]; return globalThis.shared[0] === shared[0]; });
show('shared', text(globalThis.shared));
