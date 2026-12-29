//! `startsWith`, `endsWith`, `includes` and `indexOf` of texts of all kinds, compared with what reading them gives.

#[path = "support/tiers.rs"]
mod tiers;

#[test]
fn searches_find_what_reading_does() {
    tiers::check(
        r#"(() => {
          const long = 'the quick brown fox jumps over the lazy dog, again and again and again';
          const whole = 'abcdefghijklmnopqrstuvwxyz';
          const joined = whole.repeat(20) + long;
          const made = n => { let s = ''; for (let i = 0; i < n; i++) s += whole[i % 26]; return s; };
          const texts = ['', 'a', 'ab', 'abc', whole, whole.slice(0, 9), long.slice(4, 60), long.slice(20), joined, joined.slice(3, 300), made(300), made(7), 'äbcdefghijk', 'abcdefgä', '\u{1f600}abc', 'ab\0c', '\0'];
          const parts = ['', 'a', 'b', 'ab', 'abc', 'abcd', 'abcde', 'abcdef', 'abcdefg', 'abcdefgh', 'abcdefghi', 'abcdefghij', long.slice(4, 9), long.slice(4, 30), 'again', 'z', 'yz', 'c', 'ä', 'é', '\ud83d', '\0', 'b\0', 'xyz' + 'the', whole.slice(18, 26), whole.slice(17, 26), made(40)];
          const places = [undefined, 0, 1, 3, -1, 2.5, 1000, NaN, '1'];
          const f = {
            starts: (s, p) => s.startsWith(p), ends: (s, p) => s.endsWith(p), has: (s, p) => s.includes(p), at: (s, p) => s.indexOf(p),
            startsAt: (s, p, n) => s.startsWith(p, n), endsAt: (s, p, n) => s.endsWith(p, n), hasAt: (s, p, n) => s.includes(p, n), atAt: (s, p, n) => s.indexOf(p, n),
            fixed: s => (s.startsWith('ab') ? 1 : 0) + (s.endsWith('z') ? 2 : 0) + (s.startsWith('') ? 4 : 0) + (s.endsWith('again and again') ? 8 : 0) + s.indexOf('c'),
          };
          const slow = {
            starts: (s, p) => s.slice(0, p.length) === p, ends: (s, p) => s.length >= p.length && s.slice(s.length - p.length) === p,
            at: (s, p) => { for (let i = 0; i + p.length <= s.length; i++) if (s.slice(i, i + p.length) === p) return i; return -1; },
          };
          const out = [];
          let wrong = 0;
          const hash = (h, v) => Math.imul(h ^ (typeof v === 'number' ? v + 2 : v ? 1 : 0), 16777619) >>> 0;
          let h = 7;
          for (let round = 0; round < 12; round++) for (const s of texts) {
            h = hash(h, f.fixed(s));
            for (const p of parts) {
              const at = f.at(s, p), starts = f.starts(s, p), ends = f.ends(s, p), has = f.has(s, p);
              if (starts !== slow.starts(s, p) || ends !== slow.ends(s, p) || at !== slow.at(s, p) || has !== at >= 0) wrong++;
              h = hash(hash(h, at), starts + 2 * ends);
            }
          }
          out.push(wrong, h);
          for (const s of texts) for (const p of parts.slice(0, 14)) for (const n of places) h = hash(hash(hash(hash(h, f.startsAt(s, p, n)), f.endsAt(s, p, n)), f.hasAt(s, p, n)), f.atAt(s, p, n));
          out.push(h);
          const odd = [undefined, null, 1, true, /a/, { toString() { return 'ab'; } }, Symbol.iterator, ['a']];
          for (const p of odd) for (const g of [f.starts, f.ends, f.has, f.at]) { try { out.push(g('nullundefined1trueab', p)); } catch (e) { out.push(e.name); } }
          for (const s of [undefined, null, 12, ['a', 'b']]) for (const g of [f.starts, f.at]) { try { out.push(g(s, '1')); } catch (e) { out.push(e.name); } }
          return out.join(' ');
        })()"#,
        "0 2654515219 3262885805 false false true 4 true false true 0 false false true 13 false false true 14 TypeError TypeError TypeError -1 false true true 18 TypeError TypeError TypeError TypeError false false true 18 TypeError TypeError TypeError TypeError TypeError TypeError TypeError -1",
    );
}
