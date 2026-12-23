//! Patterns of several realms, and matches that are large or take too long.

#[path = "support/tiers.rs"]
mod tiers;

/// What all programs start with.
const SHARED: &str = r#"const lines = (...all) => all.map(f => { try { const v = f(); return typeof v === 'object' && v !== null ? JSON.stringify(v) : String(v); } catch (e) { return (e instanceof Error) + e.name; } }).join('\n');
function hot(f) { let r; for (let i = 0; i < 1500; i++) r = f(i); return r; }
"#;

fn check(program: &str, expected: &str) {
    tiers::check(&[SHARED, program].concat(), expected);
}

/// What a method gives is of the realm of the method, and so is what it tells of the last match.
#[test]
fn patterns_of_another_realm() {
    check(
        "(() => {
           const realm = $262.createRealm(), their = realm.global, evalScript = text => realm.evalScript(text);
           const theirs = evalScript('/a(b)?/g'), make = evalScript('(function (i) { const re = /a(.)/g; re.lastIndex = i & 1; return re; })');
           const from = v => v instanceof Array ? 'ours' : v instanceof their.Array ? 'theirs' : 'none';
           /o(u)r/.exec('our');
           return lines(
             () => [theirs instanceof RegExp, theirs instanceof their.RegExp, from(hot(() => (theirs.lastIndex = 0, theirs.exec('ab')))), their.RegExp.$1, RegExp.$1],
             () => [from(hot(() => (theirs.lastIndex = 0, RegExp.prototype.exec.call(theirs, 'ac')))), String(their.RegExp.$1), String(RegExp.$1)],
             () => [hot(() => 'xab'.replace(theirs, '-')), hot(() => 'xab'.search(theirs)), from(hot(() => 'xab'.match(theirs))), from(hot(() => 'xabx'.split(theirs)))],
             () => [their.String.prototype.replace.call('aa', /a/g, 'b'), from(their.String.prototype.split.call('a-b', /-/)), from(their.String.prototype.split.call('a-b', '-'))],
             () => { let seen = new Set(), last; hot(i => { last = make(i); seen.add(last); }); return [seen.size, last.lastIndex, Object.getPrototypeOf(last) === their.RegExp.prototype, last.exec('xay')[1]]; },
             () => { their.RegExp.prototype.exec = () => null; return [hot(() => /a/.test('a')), hot(i => make(i).test('ab')), hot(() => 'a'.replace(/a/, 'b')), hot(() => 'ab'.replace(theirs, '-'))]; },
           );
         })()",
        "[false,true,\"theirs\",\"b\",\"u\"]\n[\"ours\",\"b\",\"\"]\n[\"x-\",1,\"theirs\",\"theirs\"]\n[\"bb\",\"ours\",\"theirs\"]\n[1500,1,true,\"y\"]\n[true,false,\"b\",\"ab\"]",
    );
}

/// A match that would take too long ends with an error, and the pattern works as before.
#[test]
fn too_much_work() {
    check(
        "(() => {
           const re = /(a+)+$/, all = /(a+)+$/g, text = 'a'.repeat(40) + 'b', last = () => (/(a)(aa)/.exec('aaa'), [RegExp.$1, RegExp.$2]);
           last();
           return lines(
             () => re.exec(text), () => re.test(text), () => text.match(all), () => text.replace(all, ''), () => text.search(re), () => text.split(re),
             () => [hot(() => re.exec('aaa')), (all.lastIndex = 0, all.test('aaa'), all.lastIndex)], last,
           );
         })()",
        "trueRangeError\ntrueRangeError\ntrueRangeError\ntrueRangeError\ntrueRangeError\ntrueRangeError\n[[\"aaa\",\"aaa\"],3]\n[\"a\",\"aa\"]",
    );
}

/// Results with more groups than there is room for beside them.
#[test]
fn many_groups() {
    check(
        "lines(...[0, 1, 2, 3, 4, 5, 8, 19, 20, 21, 40].map(n => () => {
           const re = new RegExp('(a)?'.repeat(n) + 'b'), text = 'a'.repeat(n >> 1) + 'b';
           const m = hot(() => re.exec(text));
           m.push('more'); m.index++; m.extra = 1;
           return [m.length, m.filter(v => v === 'a').length, m.index, m.input, m.groups === undefined, Object.keys(m).slice(n + 1).join(), text.replace(re, '$1-$2-$10-$21').length];
         }))",
        "[2,0,1,\"b\",true,\"1,index,input,groups,extra\",13]\n[3,0,1,\"b\",true,\"2,index,input,groups,extra\",9]\n[4,1,1,\"ab\",true,\"3,index,input,groups,extra\",7]\n[5,1,1,\"ab\",true,\"4,index,input,groups,extra\",7]\n[6,2,1,\"aab\",true,\"5,index,input,groups,extra\",9]\n[7,2,1,\"aab\",true,\"6,index,input,groups,extra\",9]\n[10,4,1,\"aaaab\",true,\"9,index,input,groups,extra\",9]\n[21,9,1,\"aaaaaaaaab\",true,\"20,index,input,groups,extra\",7]\n[22,10,1,\"aaaaaaaaaab\",true,\"21,index,input,groups,extra\",8]\n[23,10,1,\"aaaaaaaaaab\",true,\"22,index,input,groups,extra\",6]\n[42,20,1,\"aaaaaaaaaaaaaaaaaaaab\",true,\"41,index,input,groups,extra\",6]",
    );
}

/// Pieces of a long text, some of which are parts of it, and what is left when it is gone.
#[test]
fn long_texts() {
    check(
        r#"(() => {
           let text = ''; for (let i = 0; i < 400; i++) text += 'word' + i + (i % 7 ? ' ' : ', ');
           const words = text.match(/\w+/g), parts = text.split(/,\s*/), long = /(.*?),(.*)/.exec(text), wide = '\u20ac' + text + '\u{1F600}';
           text = null;
           return lines(
             () => [words.length, words[399], parts.length, parts[1].length, long[1], long[2].length, long.input.length],
             () => [wide.match(/\w+/g).length, wide.split(/,\s*/)[3], /.(?!.)/u.exec(wide)[0].length, /.(?!.)/.exec(wide)[0].length, wide.replace(/\W+/g, '').length],
           );
         })()"#,
        "[400,\"word399\",59,41,\"word0\",3142,3148]\n[400,\"word15 word16 word17 word18 word19 word20 word21\",2,1,2690]",
    );
}
