//! Loops over iterator objects: those that a program cannot tell the steps of, and those that it changed.

#[path = "support/tiers.rs"]
mod tiers;

#[test]
fn inner_sequences_finish_at_their_current_length() {
    tiers::check(
        r#"(() => {
            function count(table, rounds) {
                let count = 0, sum = 0;
                for (let r = 0; r < rounds; r++) {
                    for (const n of table) {
                        count++;
                        if (n === 7) table.push(9);
                        if (n === 4) table.length = 1;
                        if (n === -1) break;
                        sum += n === undefined ? 50 : n;
                    }
                }
                return count + "/" + sum;
            }
            let bad = 0;
            for (let k = 0; k < 1800; k++) {
                if (count([1, 2, 3], 8) !== "24/48") bad++;
            }
            const proto = Object.create(Array.prototype);
            proto[1] = 8;
            const inherited = [2,,5];
            Object.setPrototypeOf(inherited, proto);
            const lists = [[], [2, -1, 5], [3,,1], inherited, [4, 3], [1, 7]];
            return [bad, ...lists.map(v => count(v, 3))].join();
        })()"#,
        "0,0/0,6/6,9/162,9/45,3/12,12/78",
    );
}

#[test]
fn nested_text_steps_advance_past_a_whole_character() {
    tiers::check(
        r#"(() => {
            let count = 0, pairs = 0;
            for (let i = 0; i < 2500; i++) {
                const text = i % 2 ? "a🌳b" : "";
                for (const ch of text) {
                    count++;
                    if (ch.length === 2) pairs++;
                }
            }
            return count + "/" + pairs;
        })()"#,
        "3750/1250",
    );
}

#[test]
fn steps_give_what_the_iterators_have() {
    tiers::check(
        r#"(() => {
          const text = Array.from({ length: 40 }, (_, i) => 'n' + i * 7 % 13).join(' ');
          const list = Array.from({ length: 30 }, (_, i) => i % 4 ? { at: i } : 'text ' + i);
          const map = new Map(list.map((v, i) => [i % 3 ? i : 'k' + i, v])), set = new Set(list);
          const size = v => typeof v === 'string' ? v.length : Array.isArray(v) ? size(v[0]) + size(v[1]) : typeof v === 'number' ? v : v.at;
          const sum = over => { let n = 0; for (const v of over) n += size(v); return n; };
          const last = over => { let kept; for (const v of over) kept = v; return size(kept); };
          const first = (over, most) => { let n = 0; for (const v of over) { if (n >= most) return [n, size(v)]; n++; } return [n]; };
          const matches = re => { let n = 0; for (const m of text.matchAll(re)) { if (m.index % 5 === 0) continue; n += m.index + m[0].length + m.input.length; } return n; };
          const rest = over => { const all = []; for (const v of over) { all.push(size(v)); if (all.length > 3) break; } for (const v of over) all.push(size(v)); return all.length; };
          const pairs = over => { let n = 0; for (const [a, b] of over) n += size(a) * 2 + size(b); return n; };
          const nested = () => { let n = 0; for (const m of text.matchAll(/n(\d+)/g)) for (const c of m.values()) n += c.length; return n; };
          const steps = [
            () => sum(list.values()), () => sum(list.entries()), () => sum(list.keys()), () => sum(map.values()), () => sum(map.keys()), () => sum(set.values()),
            () => last(list.values()), () => last(map.values()), () => last(set.values()), () => first(list.values(), 7), () => first(map.values(), 99), () => first([].values(), 1),
            () => matches(/\d+/g), () => matches(/x/g), () => matches(/(n)(\d)?/g), () => rest(list.values()), () => rest(map.values()), () => rest(text.matchAll(/n/g).map?.(m => m.index) ?? list.keys()),
            () => pairs(list.entries()), () => pairs(map.entries()), nested,
          ];
          const run = () => steps.map(f => { let r; for (let i = 0; i < 400; i++) r = f(); return r; }).join(' ');
          const out = [run()];
          const itself = list.values();
          let calls = 0;
          itself.next = function () { return calls++ < 3 ? { value: 'xx', done: false } : { value: 'yyy', done: true }; };
          out.push(sum(itself), calls);
          const Values = Object.getPrototypeOf([].values()), { next } = Values;
          Values.next = function () { const r = next.call(this); if (!r.done && typeof r.value === 'string') r.value += '!'; return r; };
          out.push(sum(list.values()), last(list.values()));
          Values.next = next;
          const { exec } = RegExp.prototype;
          RegExp.prototype.exec = function (s) { const m = exec.call(this, s); if (m) m.index = 1; return m; };
          out.push(matches(/\d+/g));
          RegExp.prototype.exec = exec;
          out.push(matches(/\d+/g));
          const grows = [1, 2, 3], seen = [];
          for (const v of grows.values()) { seen.push(v); if (grows.length < 9) grows.push(v * 2); }
          out.push(seen.join());
          return out.join('\n');
        })()"#,
        "376 811 435 376 326 376 29 29 29 7,7 30 0 6074 0 6078 30 30 4 1246 1028 138\n6\n4\n384\n29\n5209\n6074\n1,2,3,2,4,6,4,8,12",
    );
}
