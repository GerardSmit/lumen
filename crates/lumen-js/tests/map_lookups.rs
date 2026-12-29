//! `get` and `has` of maps and sets of all sizes, by keys of all kinds.

#[path = "support/tiers.rs"]
mod tiers;

#[test]
fn lookups_find_the_entries_of_the_same_keys() {
    tiers::check(
        r#"(() => {
          const out = [];
          const objects = Array.from({ length: 40 }, (_, i) => ({ i }));
          const symbol = Symbol('s'), long = 'a text that has more than sixteen bytes';
          const joined = (n) => { let t = ''; for (let i = 0; i < n; i++) t += 'xy'; return t; };
          const kinds = {
            numbers: [0, 1, 1.5, -1, 2 ** 31, 2 ** 53, 2 ** 53 + 2, 1e300, 5e-324, Infinity, -Infinity, NaN],
            texts: ['', 'a', 'b', 'ab', 'seven77', 'eight888', 'nine99999', 'fifteen-bytes-x', 'sixteen-bytes-xy', 'seventeen-bytes-x', long, 'é', 'a\0b', '\ud800', joined(200)],
            objects,
            others: [undefined, null, true, false, 1n, symbol, Math.max],
          };
          // The same keys as other values, and values that are no keys.
          const again = {
            numbers: [-0, 3 - 2, 3 / 2, 1 - 2, 2 ** 30 * 2, 2 ** 52 * 2, 2 ** 53 + 3, 1e299 * 10, 5e-324, 1 / 0, -1 / 0, 0 / 0],
            texts: ['', 'a', 'b', 'a' + 'b'.trim(), ['seven', 77].join(''), ['eight', 888].join(''), ['nine', 99999].join(''), ['fifteen', 'bytes', 'x'].join('-'),
              ['sixteen', 'bytes', 'xy'].join('-'), ['seventeen', 'bytes', 'x'].join('-'), long.split('').join(''), 'E\u0301'.normalize('NFC').toLowerCase(), 'a\0' + 'b', '\ud800\udc00'[0], joined(200)],
            objects,
            others: [undefined, null, true, false, BigInt(1), symbol, Math.max],
          };
          const absent = [2, -1.5, 'c', 'aa', 'eight889', 'Eight888', 'fifteen-bytes-y', 'sixteen_bytes-xy', 'a\0c', '1', '0', 'null', {}, [], 2n, Symbol('s'), Math.min, joined(199), 0.1 + 0.2];
          const get = (m, keys) => { let r = 0; for (let i = 0; i < keys.length; i++) { const v = m.get(keys[i]); r = r * 31 + (v === undefined ? 7 : v) | 0; } return r; };
          const has = (m, keys) => { let r = 0; for (let i = 0; i < keys.length; i++) r = r * 3 + (m.has(keys[i]) ? 1 : 0) | 0; return r; };
          const test = (make, read, keys) => read(make, keys);
          const makers = {
            all: () => Object.values(kinds).flat(),
            few: () => [0, 'ab', objects[3], NaN, long, 1.5],
            one: () => ['eight888'],
            none: () => [],
            numbers: () => Array.from({ length: 1000 }, (_, i) => i * 7),
            texts: () => Array.from({ length: 1000 }, (_, i) => 'k' + i).concat(kinds.texts),
          };
          for (const [name, keys] of Object.entries(makers)) {
            const list = keys(), map = new Map(list.map((k, i) => [k, i + 1])), set = new Set(list);
            for (let round = 0; round < 60; round++) {
              const line = [];
              for (const from of [kinds, again]) for (const kind in from) line.push(test(map, get, from[kind]), has(map, from[kind]), has(set, from[kind]));
              line.push(get(map, absent), has(map, absent), has(set, absent));
              if (round === 0 || round === 59) out.push(name + ' ' + line.join(' '));
              // Entries that are gone, and an index made anew.
              if (round === 57) for (let i = 0; i < list.length; i += 3) { map.delete(list[i]); set.delete(list[i]); }
              if (round === 58) for (let i = 0; i < list.length; i += 6) { map.set(list[i], -i); set.add(list[i]); }
            }
          }
          const weak = new WeakMap(objects.slice(5).map((o, i) => [o, i])), weakSet = new WeakSet(objects.slice(7));
          for (let i = 0; i < 300; i++) { const r = [get(weak, objects), has(weak, objects), has(weakSet, objects), has(weak, kinds.others), has(weakSet, kinds.texts)].join(' '); if (i % 299 === 0) out.push(r); }
          // A map that changes while a loop reads it.
          const grown = (n) => { const m = new Map(); let s = 0; for (let i = 0; i < n; i++) { if (m.has(i >> 1)) s += m.get(i >> 1); m.set(i, i * 2); if (i % 5 === 0) m.delete(i - 10); } return s + ' ' + m.size; };
          const words = (n) => { const m = new Map(); for (let i = 0; i < n; i++) { const k = 'w' + i % 37; m.set(k, (m.get(k) ?? 0) + i); } return [...m.values()].reduce((a, b) => (a * 7 + b) % 1000003, 0); };
          for (let i = 0; i < 100; i++) { const r = grown(400) + ' ' + words(500); if (i % 99 === 0) out.push(r); }
          // Another receiver.
          const other = (m, k) => { try { return m.get(k); } catch (e) { return e.constructor.name; } };
          for (let i = 0; i < 300; i++) other(new Map([[1, 2]]), 1);
          out.push([{ get: (k) => k + 1 }, new Set([1]), new WeakMap(), Object.create(Map.prototype)].map((m) => String(other(m, 1))).join(' '));
          return out.join('\n');
        })()"#,
        "all -1332001594 265720 265720 198153620 7174453 7174453 925695508 344978448 344978448 -2032014553 1093 1093 -1332001594 265477 265477 198153620 7174453 7174453 925695508 344978448 344978448 -2032014553 1093 1093 -524889049 0 0\n\
         all 1334305044 259150 259150 2024140925 6997063 6997063 -1088760418 -864670037 -864670037 -2090200871 1012 1012 1706484007 258907 258907 2024140925 6997063 6997063 -1088760418 -864670037 -864670037 -2090200871 1012 1012 -524889049 0 0\n\
         few 928377828 196831 196831 1524263946 177228 177228 1235759996 -1953380655 -1953380655 2124642663 0 0 928377828 196831 196831 1524263946 177228 177228 1235759996 -1953380655 -1953380655 2124642663 0 0 -524889049 0 0\n\
         few 799295112 196830 196830 1524263946 177228 177228 1235759996 -1953380655 -1953380655 2124642663 0 0 799295112 196830 196830 1524263946 177228 177228 1235759996 -1953380655 -1953380655 2124642663 0 0 -524889049 0 0\n\
         one 1506360640 0 0 -944361683 19683 19683 -1740144256 0 0 2124642663 0 0 1506360640 0 0 -944361683 19683 19683 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         one 1506360640 0 0 -747848178 19683 19683 -1740144256 0 0 2124642663 0 0 1506360640 0 0 -747848178 19683 19683 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         none 1506360640 0 0 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 1506360640 0 0 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         none 1506360640 0 0 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 1506360640 0 0 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         numbers 731864326 177147 177147 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 731864326 177147 177147 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         numbers 602781607 177147 177147 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 602781607 177147 177147 -2123442713 0 0 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         texts 1506360640 0 0 1137092848 7174453 7174453 -1740144256 0 0 2124642663 0 0 1506360640 0 0 1137092848 7174453 7174453 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         texts 1506360640 0 0 624594081 7154743 7154743 -1740144256 0 0 2124642663 0 0 1506360640 0 0 624594081 7154743 7154743 -1740144256 0 0 2124642663 0 0 -524889049 0 0\n\
         1104533130 1821920205 -752001599 0 0\n\
         1104533130 1821920205 -752001599 0 0\n\
         64040 322 483897\n\
         64040 322 483897\n\
         2 TypeError undefined TypeError",
    );
}
