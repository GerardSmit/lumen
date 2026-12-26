//! Patterns: what the methods of strings and RegExps give for many patterns and texts, with what a program can see of it.

#[path = "support/tiers.rs"]
mod tiers;

/// What all programs start with.
const SHARED: &str = r#"'use strict';
const show = v => {
  if (Array.isArray(v)) {
    let t = '[' + v.map(show).join(',') + ']';
    if ('index' in v) t += '@' + v.index + '<' + show(v.input) + '>' + (v.groups ? show(Object.entries(v.groups)) : 'g:' + v.groups);
    if (v.indices) t += '|' + show(v.indices) + (v.indices.groups ? show(Object.entries(v.indices.groups)) : '');
    return t;
  }
  return typeof v === 'string' ? JSON.stringify(v) : String(v);
};
let hash = 0, n = 0;
const mix = t => { n++; for (let i = 0; i < t.length; i++) hash = (Math.imul(hash, 31) + t.charCodeAt(i)) | 0; };
const seen = () => show([RegExp.input, RegExp.lastMatch, RegExp.lastParen, RegExp.leftContext, RegExp.rightContext, RegExp.$1, RegExp.$2, RegExp.$3, RegExp.$9]);
const patterns = [
  /a/, /b/g, /(a)(b)?/g, /(?:)/g, /(?:)/, /^/gm, /$/gm, /x*/g, /(?:)/y, /\w+/g, /(\w)(\d)?/g, /a|(b)|c/g, /(?<first>\w)(?<rest>\w*)/g,
  /(?<y>a)|(?<z>b)/, /b/y, /b/gy, /./gu, /./g, /./gs, /\u{1F600}/u, /[^a]/gu, /\u00e9/gi, /\bb/g, /(?<=a)b/g, /(?!b)\w/g, /(.)\1/g,
  /\s*,\s*/g, /,/, /(,)(;)?/, /a(?=b)/d, /(?<n>b)(c)?/dg, /\p{L}/gu, /[\p{L}--[a-c]]/gv, /\u017f/iu, /k/iu, /A/i,
];
const texts = [
  '', 'a', 'b', 'abab', 'xaybz', 'a,b , c;d', 'aabbcc', '\u00e9\u20aca', 'a\u{1F600}b\u{1F601}', '\u{1F600}', '\ud83d', 'x\ude00y',
  'line1\nline2\r\nab', 'Kk\u212a', 'ab'.repeat(40), '\u00e9'.repeat(30) + ',b', 'a\u2028b', '0123,;4',
];
const each = f => { for (const re of patterns) for (const t of texts) f(re, t); return n + ' ' + hash; };
"#;

fn check(program: &str, expected: &str) {
    tiers::check(&[SHARED, program].concat(), expected);
}

/// What a match gives, `lastIndex` and the last match, from the start, from behind it and from beyond the end.
#[test]
fn exec_and_test() {
    check(
        "each((re, t) => {
           re.lastIndex = 0;
           for (let k = 0; k < 4; k++) mix(show(re.exec(t)) + re.lastIndex);
           mix(seen());
           re.lastIndex = 1; mix(show(re.exec(t)) + re.lastIndex); mix(show(re.test(t)) + re.lastIndex);
           re.lastIndex = 1000; mix(show(re.test(t)) + re.lastIndex);
         });",
        "5184 1682656116",
    );
}

#[test]
fn match_and_search() {
    check(
        "each((re, t) => {
           re.lastIndex = 2; mix(show(t.match(re)) + re.lastIndex + seen());
           re.lastIndex = 3; mix(show(t.search(re)) + re.lastIndex + seen());
         });",
        "1296 -866278438",
    );
}

#[test]
fn match_all() {
    check(
        "each((re, t) => {
           if (!re.global) return;
           re.lastIndex = 1; mix(show([...t.matchAll(re)]) + re.lastIndex); mix(show(t.replaceAll(re, '$&$&')));
         });",
        "864 1188068783",
    );
}

/// With texts in which `$` stands for something, and with functions, which see the last match already.
#[test]
fn replace() {
    check(
        r#"each((re, t) => {
  for (const w of ['', '-', '[$&]', '$1$2', '$`|$\'', '$$', '$<first>$<z>', '$0$10$01', '\u00e9\u{1F600}', '$']) { re.lastIndex = 1; mix(show(t.replace(re, w)) + re.lastIndex); }
  mix(seen());
  re.lastIndex = 1;
  const by = (...a) => { mix(show(a.map(v => typeof v === 'object' ? Object.entries(v) : v))); return '<' + a[0] + RegExp.lastMatch + '>'; };
  mix(show(t.replace(re, by)) + re.lastIndex);
});"#,
        "9770 -1856528483",
    );
}

#[test]
fn replacement_templates_and_reentrant_callbacks() {
    tiers::check(
        r#"
        function check(ok) { if (!ok) throw new Error('replacement'); }
        function run() {
            const s = 'x\u{1f642}ayb';
            const re = /(?<face>\u{1f642})?(a)|(b)/gu;
            re.lastIndex = 99;
            check(s.replace(re, '<$3$2:$<face>>') === 'x<a:\u{1f642}>y<b:>');
            check(re.lastIndex === 0 && RegExp.lastMatch === 'b');
            check('ab'.replace(/(?:)/g, '.') === '.a.b.');
            check('\u{1f642}'.replace(/(?:)/gu, '.') === '.\u{1f642}.');
            check('\ud83dx\ude42'.replace(/x/g, '') === '\u{1f642}');
            const sticky = /a/y;
            sticky.lastIndex = 3;
            check(s.replace(sticky, 'AA') === 'x\u{1f642}AAyb' && sticky.lastIndex === 4);
            check(s.replace(sticky, 'AA') === s && sticky.lastIndex === 0);
            let calls = 0;
            const t = s.replace(re, (whole, face, a, b, pos, src, names) => {
                if (!calls++) check(RegExp.lastMatch === 'b');
                check(src === s && face === names.face && re.lastIndex === 0);
                return pos + ':' + whole.replace(/./gu, c => c === 'b' ? 'B' : '*');
            });
            check(calls === 2 && t === 'x1:**y5:B');
        }
        for (let k = 0; k < 40; ++k) run();
        'ok'
        "#,
        "ok",
    );
}

#[test]
fn split() {
    check(
        "each((re, t) => {
           for (const limit of [undefined, 0, 1, 2, 3, -1, 4294967297]) { re.lastIndex = 1; mix(show(t.split(re, limit)) + re.lastIndex + seen()); }
         });",
        "4536 -639124465",
    );
}

/// A string to look for may begin or end within a character.
#[test]
fn strings_for_patterns() {
    check(
        r#"for (const w of ['', '-', '[$&]', '$1$2', '$`|$\'', '$$', '\u00e9\u{1F600}', '$', x => '(' + x + ')', (a, b, c) => b + c.length])
  for (const p of ['', 'a', 'b', 'ab', '\ud83d', '\ude00', '\u{1F600}', '\u00e9', 'zz', ','])
    for (const t of texts) { mix(show(t.replace(p, w))); mix(show(t.replaceAll(p, w))); mix(show(t.split(p))); mix(show(t.split(p, 2))); }
n + ' ' + hash"#,
        "7200 -1749994333",
    );
}

/// What is no string becomes one.
#[test]
fn other_values() {
    check(
        "for (let round = 0; round < 40; round++)
           for (const v of [undefined, null, 5, true, 1.5, 'x', 10n]) for (const re of [/und(e)?/g, /5/, /true/, /nu/y]) {
             re.lastIndex = 0; mix(show(re.exec(v))); re.lastIndex = 0; mix(show(re.test(v))); mix(show('a5undefinednulltrue'.replace(re, v)));
             mix(show('abc'.match(v))); mix(show('undefined1.5'.search(v))); mix(show('a1b5c'.split(v, 3)));
           }
         n + ' ' + hash",
        "6720 -1858993272",
    );
}
