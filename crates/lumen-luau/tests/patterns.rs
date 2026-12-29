//! Lua pattern matching, ported from `tests/conformance/pm.luau` and `strings.luau`.

mod common;
use common::*;
use lumen_luau::obj::{new_native, new_table, table, table_mut};
use lumen_luau::table::Table;
use lumen_luau::{LResult, Runtime, Value};

/// `f(s, p)`: the matched substring of `string.find`, or nil.
fn f(rt: &mut Runtime, src: &[u8], p: &[u8]) -> Option<Vec<u8>> {
    let r = ok(rt, "string.find", &[s(src), s(p)]);
    match (&r[0], r.get(1)) {
        (Value::Num(i), Some(Value::Num(e))) => Some(src[*i as usize - 1..*e as usize].to_vec()),
        _ => None,
    }
}

fn find(rt: &mut Runtime, src: &[u8], p: &[u8]) -> Vec<Value> {
    ok(rt, "string.find", &[s(src), s(p)])
}

fn gsub(rt: &mut Runtime, src: &[u8], p: &[u8], r: Value, max: Option<f64>) -> (Vec<u8>, f64) {
    let mut args = vec![s(src), s(p), r];
    if let Some(m) = max {
        args.push(n(m));
    }
    let out = ok(rt, "string.gsub", &args);
    let Value::Num(c) = out[1] else { panic!() };
    (bytes(&out[0]), c)
}

fn gsub_s(rt: &mut Runtime, src: &[u8], p: &[u8], r: &[u8]) -> Vec<u8> {
    gsub(rt, src, p, s(r), None).0
}

#[test]
fn find_basics() {
    let rt = &mut rt();
    check(&find(rt, b"", b""), &[n(1.0), n(0.0)]);
    check(&find(rt, b"alo", b""), &[n(1.0), n(0.0)]);
    check(&ok(rt, "string.find", &[s(b"a\0o a\0o a\0o"), s("a"), n(1.0)]), &[n(1.0), n(1.0)]);
    check(&ok(rt, "string.find", &[s(b"a\0o a\0o a\0o"), s(b"a\0o"), n(2.0)]), &[n(5.0), n(7.0)]);
    check(&ok(rt, "string.find", &[s(b"a\0o a\0o a\0o"), s(b"a\0o"), n(9.0)]), &[n(9.0), n(11.0)]);
    check(&ok(rt, "string.find", &[s(b"a\0a\0a\0a\0\0ab"), s(b"\0ab"), n(2.0)]), &[n(9.0), n(11.0)]);
    check(&find(rt, b"a\0a\0a\0a\0\0ab", b"b"), &[n(11.0), n(11.0)]);
    check(&find(rt, b"a\0a\0a\0a\0\0ab", b"b\0"), &[Value::Nil]);
    check(&find(rt, b"", b"\0"), &[Value::Nil]);
    check(&find(rt, b"alo123alo", b"12"), &[n(4.0), n(5.0)]);
    check(&find(rt, b"alo123alo", b"^12"), &[Value::Nil]);
}

#[test]
fn single_char_classes_and_repetition() {
    let rt = &mut rt();
    let cases: &[(&[u8], &[u8], Option<&[u8]>)] = &[
        (b"aloALO", b"%l*", Some(b"alo")),
        (b"aLo_ALO", b"%a*", Some(b"aLo")),
        (b"  \n\r*&\n\r   xuxu  \n\n", b"%g%g%g+", Some(b"xuxu")),
        (b"aaab", b"a*", Some(b"aaa")),
        (b"aaa", b"^.*$", Some(b"aaa")),
        (b"aaa", b"b*", Some(b"")),
        (b"aaa", b"ab*a", Some(b"aa")),
        (b"aba", b"ab*a", Some(b"aba")),
        (b"aaab", b"a+", Some(b"aaa")),
        (b"aaa", b"^.+$", Some(b"aaa")),
        (b"aaa", b"b+", None),
        (b"aaa", b"ab+a", None),
        (b"aba", b"ab+a", Some(b"aba")),
        (b"a$a", b".$", Some(b"a")),
        (b"a$a", b".%$", Some(b"a$")),
        (b"a$a", b".$.", Some(b"a$a")),
        (b"a$a", b"$$", None),
        (b"a$b", b"a$", None),
        (b"a$a", b"$", Some(b"")),
        (b"", b"b*", Some(b"")),
        (b"aaa", b"bb*", None),
        (b"aaab", b"a-", Some(b"")),
        (b"aaa", b"^.-$", Some(b"aaa")),
        (b"aabaaabaaabaaaba", b"b.*b", Some(b"baaabaaabaaab")),
        (b"aabaaabaaabaaaba", b"b.-b", Some(b"baaab")),
        (b"alo xo", b".o$", Some(b"xo")),
        (b" \n isto \xe9 assim", b"%S%S*", Some(b"isto")),
        (b" \n isto \xe9 assim", b"%S*$", Some(b"assim")),
        (b" \n isto \xe9 assim", b"[a-z]*$", Some(b"assim")),
        (b"um caracter ? extra", b"[^%sa-z]", Some(b"?")),
        (b"", b"a?", Some(b"")),
        (b"\xe1", b"\xe1?", Some(b"\xe1")),
        (b"\xe1bl", b"\xe1?b?l?", Some(b"\xe1bl")),
        (b"  \xe1bl", b"\xe1?b?l?", Some(b"")),
        (b"aa", b"^aa?a?a", Some(b"aa")),
        (b"]]]\xe1b", b"[^]]", Some(b"\xe1")),
        (b"0alo alo", b"%x*", Some(b"0a")),
        (b"alo alo", b"%C+", Some(b"alo alo")),
    ];
    for (src, p, want) in cases {
        assert_eq!(f(rt, src, p).as_deref(), *want, "{:?} {:?}", String::from_utf8_lossy(src), String::from_utf8_lossy(p));
    }
}

#[test]
fn back_references_and_captures() {
    let rt = &mut rt();
    check(&ok(rt, "string.match", &[s("=========="), s("^([=]*)=%1$")]), &[Value::Nil]);
    check(&ok(rt, "string.match", &[s("alo xyzK"), s("(%w+)K")]), &[s("xyz")]);
    check(&ok(rt, "string.match", &[s("254 K"), s("(%d*)K")]), &[s("")]);
    check(&ok(rt, "string.match", &[s("alo "), s("(%w*)$")]), &[s("")]);
    check(&ok(rt, "string.match", &[s("alo "), s("(%w+)$")]), &[Value::Nil]);
    check(&find(rt, b"(\xe1lo)", b"%(\xe1"), &[n(1.0), n(2.0)]);
    check(
        &ok(rt, "string.match", &[s(b"\xe1lo alo"), s("^(((.).).* (%w*))$")]),
        &[s(b"\xe1lo alo"), s(b"\xe1l"), s(b"\xe1"), s("alo")],
    );
    check(&ok(rt, "string.match", &[s("0123456789"), s("(.+(.?)())")]), &[s("0123456789"), s(""), n(11.0)]);
    check(
        &ok(rt, "string.match", &[s(b"alo alx 123 b\0o b\0o"), s("(..*) (%1)")]),
        &[s(b"b\0o"), s(b"b\0o")],
    );
    for (src, p) in [("12111>", "().+%1>"), ("11", "%C*()%1"), ("", "()%1()$"), ("%;%", "()%%%1%1[")] {
        check(&ok(rt, "string.match", &[s(src), s(p)]), &[Value::Nil]);
    }
    assert_eq!(gsub(rt, b"^", b"^()%1^%fa", s(""), None), (b"^".to_vec(), 0.0));
}

#[test]
fn character_sets() {
    let rt = &mut rt();
    let abc: Vec<u8> = (0..=255u8).collect();
    let mut set = |p: &[u8]| -> Vec<u8> {
        let out = ok(rt, "string.gsub", &[s(&abc), s(p), s("")]);
        // the complement of what was removed, in byte order
        let left = bytes(&out[0]);
        abc.iter().copied().filter(|b| !left.contains(b)).collect()
    };
    assert_eq!(set(b"[\xc8-\xd2]").len(), 11);
    assert_eq!(set(b"[a-z]"), b"abcdefghijklmnopqrstuvwxyz");
    assert_eq!(set(b"[a-z%d]"), set(b"[%da-uu-z]"));
    assert_eq!(set(b"[a-]"), b"-a");
    assert_eq!(set(b"[^%W]"), set(b"[%w]"));
    assert_eq!(set(b"[]%%]"), b"%]");
    assert_eq!(set(b"[a%-z]"), b"-az");
    assert_eq!(set(b"[%^%[%-a%]%-b]"), b"-[]^ab");
    assert_eq!(set(b"%Z"), set(b"[\x01-\xff]"));
    assert_eq!(set(b"."), set(b"[\x01-\xff%z]"));
}

#[test]
fn gsub_strings() {
    let rt = &mut rt();
    assert_eq!(gsub_s(rt, b"\xe1lo \xe1lo", b"\xe1", b"x"), b"xlo xlo");
    assert_eq!(gsub_s(rt, b"alo \xe1lo  ", b" +$", b""), b"alo \xe1lo");
    assert_eq!(gsub_s(rt, b"  alo alo  ", b"^%s*(.-)%s*$", b"%1"), b"alo alo");
    assert_eq!(gsub_s(rt, b"alo  alo  \n 123\n ", b"%s+", b" "), b"alo alo 123 ");
    let (a, c) = gsub(rt, b"ab\xe7 d", b"(.)", s("%1@"), None);
    assert_eq!((a.as_slice(), c), (&b"a@b@\xe7@ @d@"[..], 5.0));
    assert_eq!(gsub_s(rt, b"ab\xe7 d", b"", b"@"), b"@a@b@\xe7@ @d@");
    let (a, c) = gsub(rt, b"ab\xe7d", b"(.)", s("%0@"), Some(2.0));
    assert_eq!((a.as_slice(), c), (&b"a@b@\xe7d"[..], 2.0));
    assert_eq!(gsub_s(rt, b"alo alo", b"()[al]", b"%1"), b"12o 56o");
    assert_eq!(gsub_s(rt, b"abc=xyz", b"(%w*)(%p)(%w+)", b"%3%2%1-%0"), b"xyz=abc-abc=xyz");
    assert_eq!(gsub_s(rt, b"abc", b"%w", b"%1%0"), b"aabbcc");
    assert_eq!(gsub_s(rt, b"abc", b"%w+", b"%0%1"), b"abcabc");
    assert_eq!(gsub_s(rt, b"\xe1\xe9\xed", b"$", b"\0\xf3\xfa"), b"\xe1\xe9\xed\0\xf3\xfa");
    assert_eq!(gsub_s(rt, b"", b"^", b"r"), b"r");
    assert_eq!(gsub_s(rt, b"", b"$", b"r"), b"r");
    assert_eq!(gsub_s(rt, b"alo 'oi' alo", b"%b''", b"\""), b"alo \" alo");
}

fn isbalanced(rt: &mut Runtime, src: &[u8]) -> bool {
    let stripped = gsub_s(rt, src, b"%b()", b"");
    same(&find(rt, &stripped, b"[()]")[0], &Value::Nil)
}

#[test]
fn balance() {
    let rt = &mut rt();
    assert!(isbalanced(rt, b"(9 ((8))(\0) 7) \0\0 a b ()(c)() a"));
    assert!(!isbalanced(rt, b"(9 ((8) 7) a b (\0 c) a"));
}

fn upper_cb(rt: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.extend(rt.call(&common::global(rt, "string.upper"), args)?);
    Ok(())
}

fn false_cb(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(Value::Bool(false));
    Ok(())
}

fn table_cb(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(new_table(Table::new()));
    Ok(())
}

#[test]
fn gsub_functions_and_tables() {
    let rt = &mut rt();
    let up = new_native("upper", upper_cb, Vec::new());
    assert_eq!(
        gsub(rt, b"um (dois) tres (quatro)", b"(%(%w+%))", up, None).0,
        b"um (DOIS) tres (QUATRO)"
    );
    assert_eq!(gsub(rt, b"alo alo", b".", new_table(Table::new()), None).0, b"alo alo");
    let mut t = Table::new();
    t.set_str("a", s("AA"));
    t.set_str("l", s(""));
    let t = new_table(t);
    assert_eq!(gsub(rt, b"alo alo", b"(.)", t.clone(), None).0, b"AAo AAo");
    let mut t2 = Table::new();
    t2.set_str("a", s("AA"));
    t2.set_str("l", s("K"));
    assert_eq!(gsub(rt, b"alo alo", b"(.).", new_table(t2), None).0, b"AAo AAo");
    let mut t3 = Table::new();
    t3.set_str("al", s("AA"));
    t3.set_str("o", Value::Bool(false));
    assert_eq!(gsub(rt, b"alo alo", b"((.)(.?))", new_table(t3), None).0, b"AAo AAo");
    let t4 = new_table(Table::from_array(vec![n(2.0), n(5.0), n(6.0)]));
    assert_eq!(gsub(rt, b"alo alo", b"().", t4, None).0, b"256 alo");

    let mut sp = Table::new();
    sp.set_str(" ", s("_"));
    assert_eq!(gsub(rt, b"a b c", b" ", new_table(sp), None), (b"a_b_c".to_vec(), 2.0));
    assert_eq!(
        gsub(rt, b"a b c", b" ", new_native("f", false_cb, Vec::new()), None),
        (b"a b c".to_vec(), 2.0)
    );
    assert_eq!(
        err(rt, "string.gsub", &[s("a b"), s(" "), new_native("f", table_cb, Vec::new())]),
        "invalid replacement value (a table)"
    );
    let _ = (table, table_mut);
}

#[test]
fn gsub_plain_patterns() {
    let rt = &mut rt();
    let cases: &[(&[u8], &[u8], Value, Option<f64>, &[u8], f64)] = &[
        (b"hello world", b"o", s("0"), None, b"hell0 w0rld", 2.0),
        (b"hello world", b" ", s(""), None, b"helloworld", 1.0),
        (b"hello world", b"world", s("there"), None, b"hello there", 1.0),
        (b"hello world", b"xyz", s("abc"), None, b"hello world", 0.0),
        (b"", b"a", s("b"), None, b"", 0.0),
        (b"aaa", b"aa", s("b"), None, b"ba", 1.0),
        (b"aaaa", b"aa", s("b"), None, b"bb", 2.0),
        (b"abab", b"aba", s("x"), None, b"xb", 1.0),
        (b",,,", b",", s(""), None, b"", 3.0),
        (b"a,b,c", b",", s(";"), Some(1.0), b"a;b,c", 1.0),
        (b"a,b,c", b",", s(";"), Some(0.0), b"a,b,c", 0.0),
        (b"a,b,c", b",", s(";"), Some(-1.0), b"a,b,c", 0.0),
        (b"a b c", b" ", n(5.0), None, b"a5b5c", 2.0),
        (b"a b", b" ", s("%0%0"), None, b"a  b", 1.0),
        (b"a b", b" ", s("%1"), None, b"a b", 1.0),
        (b"a b", b" ", s("<%%>"), None, b"a<%>b", 1.0),
        (b"a\0b\0c", b"\0", s("-"), None, b"a-b-c", 2.0),
        (b"a\0\0b", b"\0\0", s("-"), None, b"a-b", 1.0),
        (b"a]b", b"]", s("x"), None, b"axb", 1.0),
        (b"abxab", b"ab", s("-"), None, b"-x-", 2.0),
        (b"aaab", b"aab", s("x"), None, b"ax", 1.0),
        (b"ab\0cab\0c", b"b\0c", s("!"), None, b"a!a!", 2.0),
    ];
    for (src, p, r, max, want, cnt) in cases {
        assert_eq!(gsub(rt, src, p, r.clone(), *max), (want.to_vec(), *cnt));
    }
    assert!(call(rt, "string.gsub", &[s("a)b"), s(")"), s("x")]).is_err());
    assert_eq!(err(rt, "string.gsub", &[s("a b"), s(" "), s("%2")]), "invalid capture index");
    assert_eq!(err(rt, "string.gsub", &[s("a b"), s(" "), s("%")]), "invalid use of '%' in replacement string");
}

fn gmatch_all(rt: &mut Runtime, src: &[u8], p: &[u8]) -> Vec<Vec<Value>> {
    let it = ok1(rt, "string.gmatch", &[s(src), s(p)]);
    let mut out = Vec::new();
    loop {
        let r = rt.call(&it, &[]).unwrap();
        if r.is_empty() || r[0].is_nil() {
            return out;
        }
        out.push(r);
    }
}

#[test]
fn gmatch() {
    let rt = &mut rt();
    let pos: Vec<f64> = gmatch_all(rt, b"abcde", b"()").iter().map(|r| r[0].as_num().unwrap()).collect();
    assert_eq!(pos, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    let words: Vec<String> = gmatch_all(rt, b"first second word", b"%w+").iter().map(|r| text(&r[0])).collect();
    assert_eq!(words, ["first", "second", "word"]);
    let at: Vec<f64> = gmatch_all(rt, b"xuxx uu ppar r", b"()(.)%2").iter().map(|r| r[0].as_num().unwrap()).collect();
    assert_eq!(at, [3.0, 6.0, 9.0]);
    let pairs: Vec<(String, String)> = gmatch_all(rt, b"13 14 10 = 11, 15= 16, 22=23", b"(%d+)%s*=%s*(%d+)")
        .iter()
        .map(|r| (text(&r[0]), text(&r[1])))
        .collect();
    assert_eq!(pairs, [("10".into(), "11".into()), ("15".into(), "16".into()), ("22".into(), "23".into())]);
    let fr: Vec<f64> = gmatch_all(rt, b"alo alo th02 is 1hat", b"()%f[%w%d]").iter().map(|r| r[0].as_num().unwrap()).collect();
    assert_eq!(fr, [1.0, 5.0, 9.0, 14.0, 17.0]);
}

#[test]
fn frontiers() {
    let rt = &mut rt();
    assert_eq!(gsub_s(rt, b"aaa aa a aaa a", b"%f[%w]a", b"x"), b"xaa xa x xaa x");
    assert_eq!(gsub_s(rt, b"[[]] [][] [[[[", b"%f[[].", b"x"), b"x[]] x]x] x[[[");
    assert_eq!(gsub_s(rt, b"01abc45de3", b"%f[%d]", b"."), b".01abc.45de.3");
    assert_eq!(gsub_s(rt, b"01abc45 de3x", b"%f[%D]%w", b"."), b"01.bc45 de3.");
    assert_eq!(gsub_s(rt, b"function", b"%f[\x01-\xff]%w", b"."), b".unction");
    assert_eq!(gsub_s(rt, b"function", b"%f[^\x01-\xff]", b"."), b"function.");
    check(&find(rt, b"a", b"%f[a]"), &[n(1.0), n(0.0)]);
    check(&find(rt, b"a", b"%f[^%z]"), &[n(1.0), n(0.0)]);
    check(&find(rt, b"a", b"%f[^%l]"), &[n(2.0), n(1.0)]);
    check(&find(rt, b"aba", b"%f[a%z]"), &[n(3.0), n(2.0)]);
    check(&find(rt, b"aba", b"%f[%z]"), &[n(4.0), n(3.0)]);
    check(&find(rt, b"aba", b"%f[%l%z]"), &[Value::Nil]);
    check(&find(rt, b"aba", b"%f[^%l%z]"), &[Value::Nil]);
    check(&find(rt, b" alo aalo allo", b"%f[%S].-%f[%s].-%f[%S]"), &[n(2.0), n(5.0)]);
    check(&ok(rt, "string.match", &[s(" alo aalo allo"), s("%f[%S](.-%f[%s].-%f[%S])")]), &[s("alo ")]);
}

#[test]
fn malformed_patterns() {
    let rt = &mut rt();
    let cases: &[(&str, &str)] = &[
        ("(.", "unfinished capture"),
        (".)", "invalid pattern capture"),
        ("[a", "malformed pattern (missing ']')"),
        ("[]", "malformed pattern (missing ']')"),
        ("[^]", "malformed pattern (missing ']')"),
        ("[a%]", "malformed pattern (missing ']')"),
        ("[a%", "malformed pattern (missing ']')"),
        ("%b", "malformed pattern (missing arguments to '%b')"),
        ("%ba", "malformed pattern (missing arguments to '%b')"),
        ("%", "malformed pattern (ends with '%')"),
        ("%f", "missing '[' after '%f' in pattern"),
    ];
    for (p, m) in cases {
        assert_eq!(err(rt, "string.find", &[s("a"), s(p)]), *m, "{p}");
    }
    assert_eq!(err(rt, "string.gsub", &[s("alo"), s("(.)"), s("%2")]), "invalid capture index");
    assert_eq!(err(rt, "string.gsub", &[s("alo"), s("(%1)"), s("a")]), "invalid capture index %1");
    assert_eq!(err(rt, "string.gsub", &[s("alo"), s("(%0)"), s("a")]), "invalid capture index %0");
}

#[test]
fn nul_in_patterns() {
    let rt = &mut rt();
    check(&ok(rt, "string.match", &[s(b"ab\0\x01\x02c"), s(b"[\0-\x02]+")]), &[s(b"\0\x01\x02")]);
    check(&ok(rt, "string.match", &[s(b"ab\0\x01\x02c"), s(b"[\0-\0]+")]), &[s(b"\0")]);
    check(&find(rt, b"b$a", b"$\0?"), &[n(2.0), n(2.0)]);
    check(&find(rt, b"abc\0efg", b"%\0"), &[n(4.0), n(4.0)]);
    check(&ok(rt, "string.match", &[s(b"abc\0efg\0\x01e\x01g"), s(b"%b\0\x01")]), &[s(b"\0efg\0\x01e\x01")]);
    check(&ok(rt, "string.match", &[s(b"abc\0\0\0"), s(b"%\0+")]), &[s(b"\0\0\0")]);
    check(&ok(rt, "string.match", &[s(b"abc\0\0\0"), s(b"%\0%\0?")]), &[s(b"\0\0")]);
    check(&find(rt, b"abc\0\0", b"\0."), &[n(4.0), n(5.0)]);
    check(&find(rt, b"abcx\0\0abc\0abc", b"x\0\0abc\0a."), &[n(4.0), n(12.0)]);
}

#[test]
fn big_strings() {
    let rt = &mut rt();
    let a = vec![b'a'; 300_000];
    assert!(!find(rt, &a, b"^a*.?$")[0].is_nil());
    assert!(find(rt, &a, b"^a*.?b$")[0].is_nil());
    assert!(!find(rt, &a, b"^a-.?$")[0].is_nil());
}

#[test]
fn find_init_and_plain() {
    let rt = &mut rt();
    check(&ok(rt, "string.find", &[s("abc"), s("b"), n(-1.0)]), &[Value::Nil]);
    check(&ok(rt, "string.find", &[s("abc"), s("b"), n(-2.0)]), &[n(2.0), n(2.0)]);
    check(&ok(rt, "string.find", &[s("abc"), s(""), n(10.0)]), &[Value::Nil]);
    check(&ok(rt, "string.find", &[s("abc"), s(""), n(4.0)]), &[n(4.0), n(3.0)]);
    check(&ok(rt, "string.find", &[s("a.b"), s("."), n(1.0), Value::Bool(true)]), &[n(2.0), n(2.0)]);
    check(&ok(rt, "string.find", &[s("a+b"), s("+b"), n(1.0), Value::Bool(true)]), &[n(2.0), n(3.0)]);
}
