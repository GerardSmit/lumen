"use strict";
// Every literal is matched in texts of one, two and four byte elements.
const texts = [
  "", "a", "The quick brown fox, 12 or 345 jumps; over the lazy dog.", "aaaaaaaaaaaaaaaaaaaaaaaab", "foo.bar@example.com, x@y.zz",
  "line one\nline two\r\nline three", "2024-02-29 and 1999-12-31T23:59", "abcabcabc ABCabc", "'single' \"double\" 'un\"even'",
  "caf\u00e9 na\u00efve \u00c5ngstr\u00f6m 12 \u00fcber", "tab\there\u00a0and\u2003wide\u3000space\ufeffend", "\u0394\u03b4 \u03a3\u03c3\u03c2 \u0416\u0436 \u017f \u212a k",
  "emoji \u{1f600}\u{1f601} and \u{1f468}\u200d\u{1f469} 7", "half \ud83d and \ude00 x", "<b>bold</b><i>it</i><b></b>", "((a)(b(c)))", "key=value; other = \"x y\"; last=",
];
const patterns = [
  /a/, /a+/, /\d+/, /\w+/g, /\W+/g, /\s/g, /\S+/g, /[^\s,;.]+/g, /./g, /./su, /^/gm, /$/gm, /^l.*$/gm, /.*/g, /(?:)/g, /x*/g,
  /fox|dog|lazy/g, /(a|ab)(c|bcd)?/g, /(\w)\1/g, /(\w)(\w)\2\1/, /(?<y>\d{4})-(?<m>\d\d)-(?<d>\d\d)/g, /(['"])(.*?)\1/g, /\bo\w*/gi,
  /(?=[a-c])\w/g, /(?!o)\w+(?=\W|$)/g, /(?<=<b>).*?(?=<\/b>)/g, /(?<!\w)\d/g, /[\w.]+@[\w.]+\.\w{2,3}/g, /(\w+)\s*=\s*(?:"([^"]*)"|(\w*))/g,
  /\p{L}+/gu, /\p{Lu}/gu, /[\u{1f600}-\u{1f64f}]/gu, /[^\x00-\x7f]/g, /[^\x00-\x7f]/gu, /\ud83d/g, /\u{1f600}/u, /[à-öø-ÿ]/gi, /caf\u00e9/, /É/i, /σ/gi, /k/gi, /s/giu,
  /[δж]+/gi, /(δ)\1/i, /(a+)+b/, /(?:a|a)*b/, /a{3,5}/g, /a{3,5}?/g, /(?:abc){2,}/gi, /([a-z]+)([^a-z]*)$/, /\((?:[^()]|\([^()]*\))*\)/, /[^]/g, /[]/, /\0|\t/g, /\cI/, /[\b\t]/, /e/y, /\w+/gy,
];
const quote = (s) => JSON.stringify(s).replace(/[^\x20-\x7e]/g, (c) => "%" + c.charCodeAt(0).toString(16));
const spell = (m) => m === null ? "-" : `${m.index}[${m.map((x) => x === undefined ? "?" : quote(x)).join("|")}]`;
for (const re of patterns) {
  let out = `/${quote(re.source)}/${re.flags}:`;
  for (const text of texts) {
    re.lastIndex = 0;
    const m = re.exec(text);
    out += ` ${spell(m)}@${re.lastIndex}`;
    if (re.global) {
      out += "#" + [...text.matchAll(re)].map((m) => m.index + "+" + m[0].length).join(",");
      out += "=" + quote(text.replace(re, "<$&>")).length;
    }
    out += "/" + text.split(re).length + "/" + text.search(re);
  }
  console.log(out);
}

// A literal is a new object each time, with a position of its own.
const make = () => /o/g;
const [one, two] = [make(), make()];
one.test("foo");
console.log([one === two, one.lastIndex, two.lastIndex, one.source === two.source].join());
// Text that is long for the ways left to try, and much work without a match.
const long = "ab".repeat(20000);
console.log([/(?:a|b)*$/.exec(long)[0].length, /(?:(a)|(b))+/.exec(long).join().length, /^(?:ab)+c/.test(long), /(\w\w)+?$/.exec(long)[1]].join());
let sum = 0;
for (let i = 0; i < 2000; i++) for (const m of `item ${i} of ${i * 7}`.matchAll(/(\w+) (\d+)/g)) sum += Number(m[2]) + m.index;
console.log(sum);
console.log("a-b_c d".replace(/[-_ ](\w)/g, (_, c) => c.toUpperCase()) + " " + "x1y22z333".split(/(\d+)/).join("|"));
