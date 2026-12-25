//! Patterns of which a program can tell what their methods read and call, step by step.

#[path = "support/tiers.rs"]
mod tiers;

/// What all programs start with.
const SHARED: &str = r#"const log = [];
const told = () => log.splice(0).join();
const tell = f => { try { const v = f(); return typeof v === 'object' && v !== null ? JSON.stringify(v) : String(v); } catch (e) { return e.name; } };
const all = (re, t = 'xaybza') => [re.exec(t), re.test(t), t.match(re), t.search(re), t.replace(re, '-'), t.replace(re, m => m + m), t.split(re)];
function hot(re, t) { let r; for (let i = 0; i < 300; i++) { re.lastIndex = 0; r = all(re, t); } return r; }
const lines = (...all) => all.map(tell).join('\n');
const proto = RegExp.prototype;
const changed = (o, key, d, f) => { const was = Object.getOwnPropertyDescriptor(o, key); Object.defineProperty(o, key, d); try { return f(); } finally { Object.defineProperty(o, key, was); } };
"#;

fn check(program: &str, expected: &str) {
    tiers::check(&[SHARED, program].concat(), expected);
}

/// A pattern with properties of its own has its methods find those.
#[test]
fn own_properties() {
    check(
        "(() => {
           const more = /a/g; more.foo = 1;
           const none = /a/g; none.exec = s => { log.push('exec ' + s); return null; };
           const number = /a/; number.exec = () => 5;
           const mine = /a/g; mine.exec = function (s) { const m = proto.exec.call(this, s); if (m) m[0] = '<' + m[0] + '>'; return m; };
           return lines(() => hot(/a/g), () => [hot(more), more.lastIndex, more.foo], () => [all(none), told()], () => number.test('a'), () => hot(mine));
         })()",
        "[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],0,1]\n[[null,false,null,-1,\"xaybza\",\"xaybza\",[\"x\",\"ybz\",\"\"]],\"exec xaybza,exec xaybza,exec xaybza,exec xaybza,exec xaybza,exec xaybza\"]\nTypeError\n[[\"<a>\"],true,[\"<a>\",\"<a>\"],1,\"x-z-\",\"x<a><a>z<a><a>\",[\"x\",\"ybz\",\"\"]]",
    );
}

/// Whatever is in `lastIndex` counts, and what cannot be written there throws.
#[test]
fn last_index() {
    check(
        r#"(() => {
           const frozen = Object.freeze(/a/g), plain = Object.freeze(/a/), sticky = Object.freeze(/a/y), out = [];
           out.push(lines(() => frozen.test('a'), () => frozen.test('b'), () => 'aa'.replace(frozen, 'b'), () => sticky.test('ba'), () => 'ba'.search(sticky)));
           out.push(lines(() => [plain.test('a'), 'aa'.replace(plain, 'b'), 'aa'.split(plain), 'ba'.search(plain), 'ba'.match(plain)]));
           const object = /a/g; object.lastIndex = { valueOf() { log.push('valueOf'); return 1; } };
           const text = /a/g; text.lastIndex = '2';
           out.push(lines(() => [object.exec('aba').index, object.lastIndex, told()], () => [text.exec('aba').index, text.lastIndex]));
           for (const l of [-1, -0, NaN, Infinity, 1.7, 2 ** 40, undefined, null, 'x', true]) {
             const moves = /a/g, stays = /a/;
             moves.lastIndex = stays.lastIndex = l;
             out.push(tell(() => [String(l), moves.test('aaa'), moves.lastIndex, stays.test('aaa'), Object.is(stays.lastIndex, l), 'aaa'.search(stays), Object.is(stays.lastIndex, l)]));
           }
           const zero = /b/g; zero.lastIndex = -0;
           out.push(tell(() => [zero.test('a'), Object.is(zero.lastIndex, 0)]));
           return out.join('\n');
         })()"#,
        "TypeError\nTypeError\nTypeError\nTypeError\nTypeError\n[true,\"ba\",[\"\",\"\",\"\"],1,[\"a\"]]\n[2,3,\"valueOf\"]\n[2,3]\n[\"-1\",true,1,true,true,0,true]\n[\"0\",true,1,true,true,0,true]\n[\"NaN\",true,1,true,true,0,true]\n[\"Infinity\",false,0,true,true,0,true]\n[\"1.7\",true,2,true,true,0,true]\n[\"1099511627776\",false,0,true,true,0,true]\n[\"undefined\",true,1,true,true,0,true]\n[\"null\",true,1,true,true,0,true]\n[\"x\",true,1,true,true,0,true]\n[\"true\",true,2,true,true,0,true]\n[false,true]",
    );
}

#[test]
fn changes_while_it_runs() {
    check(
        "(() => {
           let n = 0;
           const other = /a(b)?/g, moved = /x/g, late = /a/g, again = /a/g;
           again.lastIndex = 3; again.compile('b', 'y');
           return lines(
             () => ['abab'.replace(other, m => { if (!n++) other.compile('b', ''); return '[' + m + ']'; }), other.source, other.lastIndex],
             () => ['axbx'.replace(moved, () => { moved.lastIndex = 5; return '-'; }), moved.lastIndex],
             () => ['aabb'.replace(late, { toString() { late.compile('b', ''); return '-'; } }), late.flags],
             () => [again.flags, again.lastIndex, again.test('b'), again.lastIndex],
           );
         })()",
        "[\"[ab][ab]\",\"b\",0]\n[\"a-b-\",5]\n[\"aa-b\",\"\"]\n[\"y\",0,true,1]",
    );
}

/// By the language `replace` asks for the flags as well.
#[test]
fn classes_of_patterns() {
    check(
        "(() => {
           class Upper extends RegExp { exec(s) { log.push('exec'); const m = super.exec(s); if (m) m[0] = m[0].toUpperCase(); return m; } }
           class Told extends RegExp { get flags() { log.push('flags'); return super.flags; } static get [Symbol.species]() { log.push('species'); return RegExp; } }
           class Plain extends RegExp {}
           return lines(
             () => [hot(new Upper('a', 'g')).slice(2), log.splice(0).length],
             () => ['bab'.split(new Told('a')), told()], () => ['aa'.replace(new Told('a', 'g'), 'b'), told()], () => [[...'aa'.matchAll(new Told('a', 'g'))].length, told()],
             () => [hot(new Plain('a', 'g')), new Plain('a') instanceof Plain],
           );
         })()",
        "[[[\"A\",\"A\"],1,\"x-ybz-\",\"xAAybzAA\",[\"x\",\"ybz\",\"\"]],5400]\n[[\"b\",\"b\"],\"species,flags\"]\n[\"bb\",\"flags\"]\n[2,\"flags,species,flags\"]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],true]",
    );
}

/// `RegExp.$1` and the like tell of the last match, also when only its place was kept.
#[test]
fn the_last_match() {
    check(
        r#"(() => {
  const seen = () => [RegExp.$1, RegExp.$2, RegExp.$3, RegExp['$&'], RegExp['$+'], RegExp['$`'], RegExp["$'"], RegExp.input, RegExp.$_];
  const out = [tell(seen)];
  /(\d)(\w)?/.exec('x1yz'); out.push(tell(seen));
  RegExp.input = 'set'; out.push(tell(seen));
  /q/.test('nothing'); out.push(tell(seen));
  /n(o)/.test('nothing'); out.push(tell(seen));
  'a1b2c3'.replace(/([a-z])(\d)/g, '$2'); out.push(tell(seen));
  'a1b2c3'.replace(/([a-z])(\d)/g, (m, a, b) => { out.push(tell(seen)); if (b === '1') /(.)/.exec('inner'); return b; }); out.push(tell(seen));
  'a,b;c'.split(/([,;])/); out.push(tell(seen));
  'a,b;c'.match(/([,;])/g); out.push(tell(seen));
  'a,b;c'.search(/;(c)/); out.push(tell(seen));
  [...'k1k2'.matchAll(/k(\d)/g)]; out.push(tell(seen));
  /(\u{1F600})(.)/u.exec('x\u{1F600}y'); out.push(tell(() => seen().map(t => t.length)));
  /b(?=(c))/.test('abcd'); out.push(tell(seen));
  /(?<=(a))b/.test('abcd'); out.push(tell(seen));
  return out.join('\n');
})()"#,
        "[\"\",\"\",\"\",\"\",\"\",\"\",\"\",\"\",\"\"]\n[\"1\",\"y\",\"\",\"1y\",\"y\",\"x\",\"z\",\"x1yz\",\"x1yz\"]\n[\"1\",\"y\",\"\",\"1y\",\"y\",\"x\",\"z\",\"set\",\"set\"]\n[\"1\",\"y\",\"\",\"1y\",\"y\",\"x\",\"z\",\"set\",\"set\"]\n[\"o\",\"\",\"\",\"no\",\"o\",\"\",\"thing\",\"nothing\",\"nothing\"]\n[\"c\",\"3\",\"\",\"c3\",\"3\",\"a1b2\",\"\",\"a1b2c3\",\"a1b2c3\"]\n[\"c\",\"3\",\"\",\"c3\",\"3\",\"a1b2\",\"\",\"a1b2c3\",\"a1b2c3\"]\n[\"i\",\"\",\"\",\"i\",\"i\",\"\",\"nner\",\"inner\",\"inner\"]\n[\"i\",\"\",\"\",\"i\",\"i\",\"\",\"nner\",\"inner\",\"inner\"]\n[\"i\",\"\",\"\",\"i\",\"i\",\"\",\"nner\",\"inner\",\"inner\"]\n[\";\",\"\",\"\",\";\",\";\",\"a,b\",\"c\",\"a,b;c\",\"a,b;c\"]\n[\";\",\"\",\"\",\";\",\";\",\"a,b\",\"c\",\"a,b;c\",\"a,b;c\"]\n[\"c\",\"\",\"\",\";c\",\"c\",\"a,b\",\"\",\"a,b;c\",\"a,b;c\"]\n[\"2\",\"\",\"\",\"k2\",\"2\",\"k1\",\"\",\"k1k2\",\"k1k2\"]\n[2,1,0,3,1,1,0,4,4]\n[\"c\",\"\",\"\",\"b\",\"c\",\"a\",\"cd\",\"abcd\",\"abcd\"]\n[\"a\",\"\",\"\",\"b\",\"a\",\"a\",\"cd\",\"abcd\",\"abcd\"]",
    );
}

#[test]
fn only_of_the_class_itself() {
    check(
        "(() => {
           /n(o)/.test('nothing');
           class V extends RegExp {}
           return lines(() => Object.create(RegExp).$1, () => V.$1, () => Object.getOwnPropertyDescriptor(RegExp, 'input').set.call({}, 'x'), () => RegExp.$1);
         })()",
        "TypeError\nTypeError\nTypeError\no",
    );
}

/// As soon as a program changes a method, a getter or the constructor, the methods use that, until it is back.
#[test]
fn methods_that_change() {
    check(
        r#"(() => {
           const re = /a/g, out = [tell(() => hot(re))], exec = proto.exec;
           proto.exec = function (s) { log.push('exec'); return exec.call(this, s); };
           out.push(tell(() => [all(re), log.splice(0).length]));
           proto.exec = exec;
           out.push(tell(() => [hot(re), log.length]));
           const { get } = Object.getOwnPropertyDescriptor(proto, 'global');
           re.lastIndex = 0;
           out.push(tell(() => changed(proto, 'sticky', { get() { log.push('sticky'); return true; } }, () => [re.flags, told()])));
           out.push(tell(() => ['aa'.replace(re, 'b'), get.call(re)]));
           for (const name of ['match', 'replace', 'search', 'split', 'matchAll']) {
             const was = proto[Symbol[name]];
             const value = function (...a) { log.push(name); return was.apply(this, a); };
             out.push(tell(() => changed(proto, Symbol[name], { value }, () => [all(re), [...'aa'.matchAll(re)].length, told()])));
           }
           out.push(tell(() => changed(proto, Symbol.split, { value: undefined }, () => 'a/a/gb'.split(re))));
           out.push(tell(() => changed(proto, 'constructor', { value: undefined }, () => 'bab'.split(re))));
           out.push(tell(() => changed(proto, 'constructor', { value: null }, () => 'bab'.split(re))));
           out.push(tell(() => changed(RegExp, Symbol.species, { get() { log.push('species'); return this; } }, () => ['bab'.split(re), told()])));
           proto.extra = 1; out.push(tell(() => [hot(re), re.extra])); delete proto.extra;
           for (let i = 0; i < 12; i++) {
             proto.exec = i & 1 ? exec : function (s) { log.push(i); return exec.call(this, s); };
             re.lastIndex = 0; re.test('a'); 'a'.replace(re, 'b');
           }
           proto.exec = exec;
           out.push(tell(() => [told(), hot(re)]));
           return out.join('\n');
         })()"#,
        "[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],18]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],0]\n[\"gy\",\"sticky\"]\n[\"bb\",true]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],2,\"match\"]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],2,\"replace,replace\"]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],2,\"search\"]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],2,\"split\"]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],2,\"matchAll\"]\n[\"a\",\"b\"]\n[\"b\",\"b\"]\nTypeError\n[[\"b\",\"b\"],\"species\"]\n[[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]],1]\n[\"0,0,0,2,2,2,4,4,4,6,6,6,8,8,8,10,10,10\",[[\"a\"],true,[\"a\",\"a\"],1,\"x-ybz-\",\"xaaybzaa\",[\"x\",\"ybz\",\"\"]]]",
    );
}

/// By the language `replace` and `match` ask `flags` alone, which asks the others.
#[test]
fn flags_that_change() {
    check(
        r#"(() => {
           const re = /a/g, get = Object.getOwnPropertyDescriptor(proto, 'flags').get, out = [];
           out.push(tell(() => changed(proto, 'flags', { get() { log.push('flags'); return get.call(this); } }, () => ['aa'.replace(re, 'b'), told()])));
           out.push(tell(() => changed(proto, 'global', { get() { log.push('global'); return false; } }, () => ['aa'.replace(re, 'b'), re.lastIndex, told()])));
           re.lastIndex = 0;
           out.push(tell(() => ['aa'.replace(re, 'b'), re.lastIndex]));
           out.push(tell(() => changed(proto, 'flags', { get() { log.push('flags'); return ''; } }, () => ['aa'.match(re), told()])));
           return out.join('\n');
         })()"#,
        "[\"bb\",\"flags\"]\n[\"ba\",1,\"global\"]\n[\"bb\",0]\n[[\"a\"],\"flags\"]",
    );
}

#[test]
fn receivers_and_arguments() {
    check(
        "(() => {
           const order = [], o = n => ({ toString() { order.push(n); return n; } }), P = String.prototype;
           P.replace.call(o('this'), /t/, o('with'));
           return lines(
             () => [new String('aba').replace(/a/g, 'x'), new String('aba').match(/a/g), new String('aba').split(/b/)],
             () => P.match.call(null, /a/), () => P.replace.call(undefined, /a/, ''), () => P.search.call(null, /a/), () => P.split.call(undefined, /a/), () => P.matchAll.call(null, /a/g),
             () => [P.match.call(121, /2/), P.split.call(121, /2/), P.replace.call(121, /2/, 3), P.search.call(121, /2/)],
             () => proto.exec.call({}, 'a'), () => proto.test.call({ exec: () => null }, 'a'), () => proto.test.call(5, 'a'), () => proto.test.call({ exec: () => 5 }, 'a'),
             () => proto[Symbol.replace].call({ flags: 'g', global: true, lastIndex: 0, n: 0, exec() { return this.n++ < 2 ? { index: this.n, 0: 'b', length: 1 } : null; } }, 'abbc', '-'),
             () => 'a'.replaceAll(/a/, 'b'), () => 'a'.matchAll(/a/), () => order,
             () => 'a'.repeat(2 ** 16).replace(/a/g, 'b'.repeat(2 ** 16)).length, () => 'a'.repeat(2 ** 16).replaceAll('a', 'b'.repeat(2 ** 16)).length,
             () => 'a-b'.split(/-/, { valueOf() { return 1; } }), () => /a/.exec(Symbol()), () => 'a'.replace(/a/, Symbol()),
             () => ['test', 'exec', 'compile', 'toString'].map(k => proto[k].name + proto[k].length), () => ['match', 'matchAll', 'replace', 'replaceAll', 'search', 'split'].map(k => P[k].name + P[k].length),
           );
         })()",
        "[\"xbx\",[\"a\",\"a\"],[\"a\",\"a\"]]\nTypeError\nTypeError\nTypeError\nTypeError\nTypeError\n[[\"2\"],[\"1\",\"1\"],\"131\",1]\nTypeError\nfalse\nTypeError\nTypeError\na--c\nTypeError\nTypeError\n[\"this\",\"with\"]\nRangeError\nRangeError\n[\"a\"]\nTypeError\nTypeError\n[\"test1\",\"exec1\",\"compile2\",\"toString0\"]\n[\"match1\",\"matchAll1\",\"replace2\",\"replaceAll2\",\"search1\",\"split2\"]",
    );
}

/// Each time a literal is evaluated there is another object, also in code that a constructor runs.
#[test]
fn literals() {
    check(
        "(() => {
           const made = [];
           for (let i = 0; i < 400; i++) { const re = /a(b)?/g; if (re.lastIndex !== 0) return 'kept'; re.exec('abab'); if (re.lastIndex !== 2) return 're' + re.lastIndex; re.lastIndex = i; if (i % 100 === 0) made.push(re); }
           const one = i => { const re = /x/y; re.lastIndex = i; return re.lastIndex + (re.sticky ? 'y' : '') + re.source; };
           let last; for (let i = 0; i < 400; i++) last = one(i);
           function* entries() { yield [/a/ instanceof RegExp && Object.getPrototypeOf(/a/) === proto, 1]; }
           class Sub { constructor() { this.re = /q/i; } }
           let subs; for (let i = 0; i < 400; i++) subs = new Sub();
           const keys = Object.getOwnPropertyDescriptor(/a/, 'lastIndex');
           return lines(() => made.map(re => re.lastIndex), () => new Set(made).size, () => last, () => [...new Map(entries())], () => [subs.re.test('Q'), String(subs.re), Object.keys(subs.re)], () => keys);
         })()",
        "[0,100,200,300]\n4\n399yx\n[[true,1]]\n[true,\"/q/i\",[]]\n{\"value\":0,\"writable\":true,\"enumerable\":false,\"configurable\":false}",
    );
}

/// Loops over all matches find what the calls of `next` give, and a `next` or `exec` of the program.
#[test]
fn every_match_in_loops() {
    check(
        r#"(() => {
           const out = [];
           const loop = (t, re) => { let r = ''; for (const m of t.matchAll(re)) r += m[0] + m.index + ','; return r; };
           const first = (t, re) => { for (const m of t.matchAll(re)) return m[0]; };
           const often = f => { let r; for (let i = 0; i < 300; i++) r = f(); out.push(r); };
           often(() => loop('a1b22c', /\d+/g));
           often(() => loop('ab', /x*/g));
           often(() => loop('\u{1F600}a', /(?:)/gu));
           often(() => first('xyz', /y|z/g));
           often(() => [...'a1b2'.matchAll(/\d/g)].join());
           often(() => Array.from('a1b2'.matchAll(/\d/g), m => m.index).join());
           often(() => { const it = 'a1b2'.matchAll(/\d/g); return [it.next().value[0], [...it].length, it.next().done, [...it].length].join(); });
           often(() => { const re = /\d/g; re.lastIndex = 2; return [[...'a1b2'.matchAll(re)].join(), re.lastIndex].join(); });
           const iterators = Object.getPrototypeOf('a'.matchAll(/a/g)), next = iterators.next;
           out.push(tell(() => next.call({})), typeof 'a'.matchAll(/a/g));
           out.push(changed(iterators, 'next', { value() { return { done: true }; }, configurable: true }, () => [...'aa'.matchAll(/a/g)].length));
           out.push(changed(proto, 'exec', { value() { log.push('exec'); return null; }, configurable: true }, () => [...'aa'.matchAll(/a/g)].length + told()));
           out.push([...'aa'.matchAll(/a/g)].length);
           return out.join('|');
         })()"#,
        "11,223,|0,1,2,|0,2,3,|y|1,2|1,3|1,1,true,0|2,2|TypeError|object|0|0exec|2",
    );
}
