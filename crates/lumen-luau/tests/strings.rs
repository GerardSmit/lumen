//! The string library and `string.format`, ported from `tests/conformance/strings.luau`.

mod common;
use common::*;
use lumen_luau::obj::{new_native, new_table, table, table_mut};
use lumen_luau::table::Table;
use lumen_luau::{LResult, Runtime, Value};

fn fmt(rt: &mut Runtime, f: &[u8], args: &[Value]) -> Vec<u8> {
    let mut a = vec![s(f)];
    a.extend_from_slice(args);
    bytes(&ok1(rt, "string.format", &a))
}

fn fmt_err(rt: &mut Runtime, f: &[u8], args: &[Value]) -> String {
    let mut a = vec![s(f)];
    a.extend_from_slice(args);
    err(rt, "string.format", &a)
}

#[test]
fn sub() {
    let rt = &mut rt();
    let cases: &[(&[u8], f64, Option<f64>, &[u8])] = &[
        (b"123456789", 2.0, Some(4.0), b"234"),
        (b"123456789", 7.0, None, b"789"),
        (b"123456789", 7.0, Some(6.0), b""),
        (b"123456789", 7.0, Some(7.0), b"7"),
        (b"123456789", 0.0, Some(0.0), b""),
        (b"123456789", -10.0, Some(10.0), b"123456789"),
        (b"123456789", 1.0, Some(9.0), b"123456789"),
        (b"123456789", -10.0, Some(-20.0), b""),
        (b"123456789", -1.0, None, b"9"),
        (b"123456789", -4.0, None, b"6789"),
        (b"123456789", -6.0, Some(-4.0), b"456"),
        (b"\x00123456789", 3.0, Some(5.0), b"234"),
        (b"\x00123456789", 8.0, None, b"789"),
    ];
    for (src, i, j, want) in cases {
        let mut a = vec![s(src), n(*i)];
        if let Some(j) = j {
            a.push(n(*j));
        }
        assert_eq!(bytes(&ok1(rt, "string.sub", &a)), *want, "{i} {j:?}");
    }
}

#[test]
fn find_and_len() {
    let rt = &mut rt();
    check(&ok(rt, "string.find", &[s("123456789"), s("345")]), &[n(3.0), n(5.0)]);
    check(&ok(rt, "string.find", &[s("1234567890123456789"), s("345"), n(3.0)]), &[n(3.0), n(5.0)]);
    check(&ok(rt, "string.find", &[s("1234567890123456789"), s("345"), n(4.0)]), &[n(13.0), n(15.0)]);
    check(&ok(rt, "string.find", &[s("1234567890123456789"), s("346"), n(4.0)]), &[Value::Nil]);
    check(&ok(rt, "string.find", &[s("1234567890123456789"), s(".45"), n(-9.0)]), &[n(13.0), n(15.0)]);
    check(&ok(rt, "string.find", &[s("abcdefg"), s(b"\0"), n(5.0), n(1.0)]), &[Value::Nil]);
    check(&ok(rt, "string.find", &[s(""), s("aaa"), n(1.0)]), &[Value::Nil]);
    check(&ok(rt, "string.find", &[s("alo(.)alo"), s("(.)"), n(1.0), n(1.0)]), &[n(4.0), n(6.0)]);
    check(&ok(rt, "string.find", &[s(""), s("1"), n(2.0)]), &[Value::Nil]);
    check(&ok(rt, "string.find", &[s("123"), s("2"), n(0.0)]), &[n(2.0), n(2.0)]);
    check(&ok(rt, "string.len", &[s("")]), &[n(0.0)]);
    check(&ok(rt, "string.len", &[s(b"\0\0\0")]), &[n(3.0)]);
    check(&ok(rt, "string.len", &[n(123.0)]), &[n(3.0)]);
    assert_eq!(err(rt, "string.len", &[]), "missing argument #1 to 'len' (string expected)");
    assert_eq!(
        err(rt, "string.len", &[Value::Bool(true)]),
        "invalid argument #1 to 'len' (string expected, got boolean)"
    );
}

#[test]
fn byte_and_char() {
    let rt = &mut rt();
    check(&ok(rt, "string.byte", &[s("a")]), &[n(97.0)]);
    check(&ok(rt, "string.byte", &[s(b"\0\0alo\0x"), n(-1.0)]), &[n(120.0)]);
    check(&ok(rt, "string.byte", &[s("ba"), n(2.0)]), &[n(97.0)]);
    check(&ok(rt, "string.byte", &[s("\n\n"), n(2.0), n(-1.0)]), &[n(10.0)]);
    check(&ok(rt, "string.byte", &[s("")]), &[]);
    check(&ok(rt, "string.byte", &[s("hi"), n(-3.0)]), &[]);
    check(&ok(rt, "string.byte", &[s("hi"), n(3.0)]), &[]);
    check(&ok(rt, "string.byte", &[s("hi"), n(9.0), n(10.0)]), &[]);
    check(&ok(rt, "string.byte", &[s("hi"), n(2.0), n(1.0)]), &[]);
    check(&ok(rt, "string.byte", &[s("hi"), n(-10.0), n(100.0)]), &[n(104.0), n(105.0)]);
    check(&ok(rt, "string.char", &[]), &[s("")]);
    check(&ok(rt, "string.char", &[n(0.0), n(255.0), n(0.0)]), &[s(b"\0\xff\0")]);
    assert_eq!(err(rt, "string.char", &[n(256.0)]), "invalid argument #1 to 'char' (invalid value)");
    assert_eq!(err(rt, "string.char", &[n(1.0), n(-1.0)]), "invalid argument #2 to 'char' (invalid value)");
}

#[test]
fn case_rep_reverse() {
    let rt = &mut rt();
    check(&ok(rt, "string.upper", &[s(b"ab\0c")]), &[s(b"AB\0C")]);
    check(&ok(rt, "string.lower", &[s(b"\0ABCc%$")]), &[s(b"\0abcc%$")]);
    check(&ok(rt, "string.rep", &[s("teste"), n(0.0)]), &[s("")]);
    check(&ok(rt, "string.rep", &[s(b"t\xe9s\x00t\xea"), n(2.0)]), &[s(b"t\xe9s\0t\xeat\xe9s\0t\xea")]);
    check(&ok(rt, "string.rep", &[s(""), n(1e9)]), &[s("")]);
    assert_eq!(err(rt, "string.rep", &[s("x"), n(2e9)]), "resulting string too large");
    check(&ok(rt, "string.reverse", &[s("")]), &[s("")]);
    check(&ok(rt, "string.reverse", &[s(b"\0\x01\x02\x03")]), &[s(b"\x03\x02\x01\0")]);
}

fn tostring_ok(_: &mut Runtime, _: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    out.push(s("ok"));
    Ok(())
}

#[test]
fn format() {
    let rt = &mut rt();
    let x = b"\"\xedlo\"\n\\";
    assert_eq!(fmt(rt, b"%q%s", &[s(x), s(x)]), b"\"\\\"\xedlo\\\"\\\n\\\\\"\"\xedlo\"\n\\");
    assert_eq!(fmt(rt, b"%q", &[s(b"\0")]), b"\"\\000\"");
    assert_eq!(fmt(rt, b"%q", &[s(b"\r")]), b"\"\\r\"");
    assert_eq!(fmt(rt, b"\0%c\0%c%x\0", &[n(228.0), n(98.0), n(140.0)]), b"\0\xe4\0b8c\0");
    assert_eq!(fmt(rt, b"", &[]), b"");
    assert_eq!(fmt(rt, b"%c%c%c%c", &[n(1.0), n(0.0), n(2.0), n(3.0)]), b"\x01\0\x02\x03");
    assert_eq!(fmt(rt, b"%5c%5c%5c%5c", &[n(1.0), n(0.0), n(2.0), n(3.0)]), b"    \x01    \0    \x02    \x03");
    assert_eq!(fmt(rt, b"%-5c%-5c%-5c%-5c", &[n(1.0), n(0.0), n(2.0), n(3.0)]), b"\x01    \0    \x02    \x03    ");
    assert_eq!(fmt(rt, b"%s\0 is not \0%s", &[s("not be"), s("be")]), b"not be\0 is not \0be");
    assert_eq!(fmt(rt, b"%%%d %010d", &[n(10.0), n(23.0)]), b"%10 0000000023");
    assert_eq!(fmt(rt, b"%f", &[n(10.3)]), b"10.300000");
    let x = fmt(rt, b"\"%-50s\"", &[s("a")]);
    assert_eq!(x.len(), 52);
    assert_eq!(&x[..4], b"\"a  ");
    let pct = vec![b'%'; 2000];
    let mut want = b"-".to_vec();
    want.extend(vec![b'%'; 20]);
    want.extend(b".20s");
    assert_eq!(fmt(rt, b"-%.20s.20s", &[s(&pct)]), want);
    let mut q = b"-".to_vec();
    q.extend(&pct);
    q.extend(b".20s");
    let quoted = fmt(rt, b"%q", &[s(&q)]);
    assert_eq!(fmt(rt, b"\"-%20s.20s\"", &[s(&pct)]), quoted);
    assert_eq!(
        fmt(rt, b"%o %u %x %X", &[n(-1.0), n(-1.0), n(-1.0), n(-1.0)]),
        b"1777777777777777777777 18446744073709551615 ffffffffffffffff FFFFFFFFFFFFFFFF"
    );
    assert_eq!(fmt(rt, b"%e %E", &[n(1.5), n(-1.5)]), b"1.500000e+00 -1.500000E+00");
    assert_eq!(fmt_err(rt, b"%##################d", &[n(1.0)]), "invalid format (repeated flags)");
    assert_eq!(fmt_err(rt, b"%.123d", &[n(1.0)]), "invalid format (width or precision too long)");
    assert_eq!(fmt_err(rt, b"%?", &[n(1.0)]), "invalid option '%?' to 'format'");
    assert!(fmt(rt, b"%99.99f", &[n(-1e308)]).len() >= 100);
    assert_eq!(fmt(rt, b"%*", &[s("hi")]), b"hi");
    assert_eq!(fmt(rt, b"%* %*", &[Value::Nil, Value::Nil]), b"nil nil");
    assert_eq!(fmt_err(rt, b"%* %* %*", &[Value::Nil, Value::Nil]), "missing argument #4");
    assert_eq!(fmt(rt, b"%*", &[s(b"a\0b\0c")]), b"a\0b\0c");
    assert_eq!(fmt(rt, b"%*", &[n(42.0)]), b"42");
    assert_eq!(fmt(rt, b"%*", &[Value::Bool(true)]), b"true");
    let mut mt = Table::new();
    mt.set_str("__tostring", new_native("ts", tostring_ok, Vec::new()));
    let mut t = Table::new();
    t.meta = new_table(mt).as_table().cloned();
    assert_eq!(fmt(rt, b"%*", &[new_table(t)]), b"ok");
    let ud = ok1(rt, "newproxy", &[Value::Bool(true)]);
    let meta = ok1(rt, "getmetatable", std::slice::from_ref(&ud));
    table_mut(meta.as_table().unwrap()).set_str("__tostring", new_native("ts", tostring_ok, Vec::new()));
    assert_eq!(fmt(rt, b"%*", &[ud]), b"ok");
    let ones = vec![n(1.0); 100];
    assert_eq!(fmt(rt, &b"%*".repeat(100), &ones), vec![b'1'; 100]);
    assert_eq!(fmt_err(rt, b"%#*", &[s("bad form")]), "'%*' does not take a form");
    assert_eq!(
        fmt_err(rt, b"%d", &[s("x")]),
        "invalid argument #2 to 'format' (number expected, got string)"
    );
    assert_eq!(fmt(rt, b"%d", &[s("12")]), b"12");
    assert_eq!(fmt(rt, b"%5.2f|%-8.3e|%g|%g|%g", &[n(2.375), n(1234.5), n(1e20), n(0.0001), n(100000.0)]), b" 2.38|1.234e+03|1e+20|0.0001|100000");
    assert_eq!(fmt(rt, b"%g %g %G", &[n(1e-5), n(123456789.0), n(f64::INFINITY)]), b"1e-05 1.23457e+08 INF");
    assert_eq!(fmt(rt, b"%x %X %#x %o %#o", &[n(255.0), n(255.0), n(255.0), n(8.0), n(8.0)]), b"ff FF 0xff 10 010");
    assert_eq!(fmt(rt, b"%+d % d %05d %-5d|", &[n(5.0), n(5.0), n(-42.0), n(7.0)]), b"+5  5 -0042 7    |");
    assert_eq!(fmt(rt, b"%.3s|%5s|%-5s|", &[s("abcdef"), s("ab"), s("ab")]), b"abc|   ab|ab   |");
    assert_eq!(fmt(rt, b"%i", &[n(3.9)]), b"3");
    for (form, want) in [("%05s", "000ab"), ("%-05s", "ab   "), ("%+5s", "   ab"), ("%+05s", "000ab"), ("% 05s", "000ab"), ("%05.1s", "0000a")] {
        assert_eq!(fmt(rt, form.as_bytes(), &[s("ab")]), want.as_bytes(), "{form}");
    }
    assert_eq!(fmt(rt, b"%05c|%-05c|", &[n(65.0), n(65.0)]), b"0000A|A    |");
    assert_eq!(fmt(rt, b"%.0f %.1f %f", &[n(0.5), n(0.25), n(f64::NAN)]), b"0 0.2 nan");
    assert_eq!(fmt(rt, b"%s", &[n(1e100)]), b"1e+100");
}

#[test]
fn table_concat() {
    let rt = &mut rt();
    let empty = new_table(Table::new());
    check(&ok(rt, "table.concat", std::slice::from_ref(&empty)), &[s("")]);
    check(&ok(rt, "table.concat", &[empty, s("x")]), &[s("")]);
    let t = new_table(Table::from_array(vec![s(b"\0"), s(b"\0\x01"), s(b"\0\x01\x02")]));
    check(&ok(rt, "table.concat", &[t, s(b".\0.")]), &[s(b"\0.\0.\0\x01.\0.\0\x01\x02")]);
    let a = new_table(Table::from_array(vec![s("xuxu"); 3000]));
    let mut want = b"xuxu123".repeat(3000);
    want.truncate(want.len() - 3);
    check(&ok(rt, "table.concat", &[a.clone(), s("123")]), &[s(&want)]);
    check(&ok(rt, "table.concat", &[a.clone(), s("b"), n(20.0), n(20.0)]), &[s("xuxu")]);
    check(&ok(rt, "table.concat", &[a.clone(), s(""), n(20.0), n(21.0)]), &[s("xuxuxuxu")]);
    check(&ok(rt, "table.concat", &[a.clone(), s(""), n(22.0), n(21.0)]), &[s("")]);
    check(&ok(rt, "table.concat", &[a, s("3"), n(2999.0)]), &[s("xuxu3xuxu")]);
    let abc = new_table(Table::from_array(vec![s("a"), s("b"), s("c")]));
    for (i, j, want) in [(1.0, Some(0.0), ""), (1.0, Some(1.0), "a"), (1.0, Some(2.0), "a,b"), (2.0, None, "b,c"), (3.0, None, "c"), (4.0, None, "")] {
        let mut args = vec![abc.clone(), s(","), n(i)];
        if let Some(j) = j {
            args.push(n(j));
        }
        check(&ok(rt, "table.concat", &args), &[s(want)]);
    }
    let bad = new_table(Table::from_array(vec![s("a"), Value::Bool(true)]));
    assert_eq!(err(rt, "table.concat", &[bad]), "invalid value (boolean) at index 2 in table for 'concat'");
}

fn split(rt: &mut Runtime, src: &[u8], sep: Option<&[u8]>) -> Vec<Vec<u8>> {
    let mut args = vec![s(src)];
    if let Some(sep) = sep {
        args.push(s(sep));
    }
    let t = ok1(rt, "string.split", &args);
    let t = table(t.as_table().unwrap());
    (1..=t.len() as i64).map(|i| bytes(&t.get_int(i))).collect()
}

#[test]
fn string_split() {
    let rt = &mut rt();
    let v = |xs: &[&[u8]]| xs.iter().map(|x| x.to_vec()).collect::<Vec<_>>();
    assert_eq!(split(rt, b"abc", Some(b"")), v(&[b"a", b"b", b"c"]));
    assert_eq!(split(rt, b"abc", Some(b"b")), v(&[b"a", b"c"]));
    assert_eq!(split(rt, b"abc", Some(b"d")), v(&[b"abc"]));
    assert_eq!(split(rt, b"abc", Some(b"c")), v(&[b"ab", b""]));
    assert_eq!(split(rt, b"a,b,c", None), v(&[b"a", b"b", b"c"]));
    assert_eq!(split(rt, b"", Some(b"")), v(&[]));
    assert_eq!(split(rt, b"", Some(b",")), v(&[b""]));
    assert_eq!(split(rt, b",", Some(b",")), v(&[b"", b""]));
    assert_eq!(split(rt, b",a,,b,", Some(b",")), v(&[b"", b"a", b"", b"b", b""]));
    assert_eq!(split(rt, b"abc", Some(b"abcd")), v(&[b"abc"]));
    assert_eq!(split(rt, b"abc", Some(b"abc")), v(&[b"", b""]));
    assert_eq!(split(rt, b"aaaa", Some(b"aa")), v(&[b"", b"", b""]));
    assert_eq!(split(rt, b"aaa", Some(b"aa")), v(&[b"", b"a"]));
    assert_eq!(split(rt, b"abababa", Some(b"aba")), v(&[b"", b"b", b""]));
    assert_eq!(split(rt, b"aabaab", Some(b"ab")), v(&[b"a", b"a", b""]));
    assert_eq!(split(rt, b"aXa,aba", Some(b"aba")), v(&[b"aXa,", b""]));
    assert_eq!(split(rt, b"a\r\nb\rc\n\r\nd", Some(b"\r\n")), v(&[b"a", b"b\rc\n", b"d"]));
    assert_eq!(split(rt, b"a\0b\0\0c", Some(b"\0")), v(&[b"a", b"b", b"", b"c"]));
    assert_eq!(split(rt, b"a\0\0b\0c", Some(b"\0\0")), v(&[b"a", b"b\0c"]));
    assert_eq!(split(rt, b"a\0b", Some(b"")), v(&[b"a", b"\0", b"b"]));
}

#[test]
fn method_calls_through_string_metatable() {
    let rt = &mut rt();
    let v = s("hello");
    let upper = lumen_luau::ops::index(rt, &v, &s("upper")).unwrap();
    check(&rt.call(&upper, &[v]).unwrap(), &[s("HELLO")]);
}

#[test]
fn pack_unpack() {
    let rt = &mut rt();
    let p = ok1(rt, "string.pack", &[s("<i4 >h z s1 d"), n(-2.0), n(258.0), s("hi"), s("abc"), n(1.5)]);
    let b = bytes(&p);
    assert_eq!(&b[..9], b"\xfe\xff\xff\xff\x01\x02hi\0");
    assert_eq!(&b[9..13], b"\x03abc");
    let r = ok(rt, "string.unpack", &[s("<i4 >h z s1 d"), p]);
    check(&r, &[n(-2.0), n(258.0), s("hi"), s("abc"), n(1.5), n(22.0)]);
    check(&ok(rt, "string.packsize", &[s("i4 i8 !8 d")]), &[n(24.0)]);
    check(&ok(rt, "string.packsize", &[s("!8 i1 i8")]), &[n(16.0)]);
    assert_eq!(err(rt, "string.packsize", &[s("s")]), "invalid argument #1 to 'packsize' (variable-length format)");
    assert_eq!(err(rt, "string.pack", &[s("i1"), n(200.0)]), "invalid argument #2 to 'pack' (integer overflow)");
    assert_eq!(err(rt, "string.pack", &[s("i17"), n(1.0)]), "integral size (17) out of limits [1,16]");
    assert_eq!(err(rt, "string.unpack", &[s("i4"), s("abc")]), "invalid argument #2 to 'unpack' (data string too short)");
    check(&ok(rt, "string.unpack", &[s("B"), s("\x05"), n(-1.0)]), &[n(5.0), n(2.0)]);
}

/// Runs `src` as a chunk that returns `true`.
fn passes(src: &str) {
    let mut rt = rt();
    let f = rt.load(src.as_bytes(), "=t").unwrap_or_else(|e| panic!("{}", e.message()));
    let got = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    check(&got, &[Value::Bool(true)]);
}

#[test]
fn char_sub_and_byte_are_the_same_in_a_hot_loop() {
    passes(
        r#"
        local function char0() local r = string.char() return r end
        local function char1(a) local r = string.char(a) return r end
        local function char3(a, b, c) local r = string.char(a, b, c) return r end
        local function sub(s, i, j) local r = string.sub(s, i, j) return r end
        local function byte1(s) local r = string.byte(s) return r end
        local function byte2(s, i) local r = string.byte(s, i) return r end
        local function byte3(s, i, j) local r = string.byte(s, i, j) return r end
        local function message(ok, e) assert(not ok, e) return (string.gsub(e, '^.-:%d+: ', '')) end
        for i = 1, 3000 do
            assert(char0() == '')
            assert(char1(65) == 'A' and char1(0) == '\0' and char1(255) == '\255')
            assert(char3(65, 66, 67) == 'ABC')
            assert(sub('abc', 3, 2) == '')
            assert(sub('abc', 2, 2) == 'b')
            assert(sub('a\0c', 2, 2) == '\0')
            assert(sub('\255x', 1, 1) == '\255')
            assert(sub('abcdef', 2, 4) == 'bcd')
            assert(byte1('abc') == 97 and byte1('\0') == 0 and byte1('\255') == 255)
            assert(byte1('') == nil and byte2('abc', 4) == nil)
            assert(byte3('abc', 1, 3) == 97)
            local a, b, c = string.byte('abc', 1, 3)
            assert(a == 97 and b == 98 and c == 99)
            assert(select('#', string.byte('abc', 4)) == 0)
        end
        for _, bad in {256, -1} do
            local once = message(pcall(function() return string.char(bad) end))
            for i = 1, 3000 do
                assert(message(pcall(char1, bad)) == once, once)
            end
            local three = message(pcall(function() return string.char(65, bad, 67) end))
            assert(message(pcall(char3, 65, bad, 67)) == three, three)
        end
        return true
    "#,
    );
}

#[test]
fn a_replaced_string_index_is_seen_at_once() {
    passes(
        r#"
        local mt = getmetatable('')
        local original = mt.__index
        local function up(s) local r = s:upper() return r end
        for i = 1, 3000 do assert(up('x') == 'X' and ('x'):upper() == 'X') end
        mt.__index = {upper = function(s) return 'mine ' .. s end}
        assert(up('x') == 'mine x' and ('x'):upper() == 'mine x')
        for i = 1, 3000 do assert(up('x') == 'mine x') end
        mt.__index = function(s, k) return function(t) return k .. ' of ' .. t end end
        assert(up('x') == 'upper of x')
        mt.__index = original
        assert(up('x') == 'X')
        for i = 1, 6000 do
            if i == 3000 then mt.__index = {upper = function() return 'swapped' end} end
            if i == 4500 then mt.__index = function() return function() return 'called' end end end
            local r = ('x'):upper()
            assert(r == (i < 3000 and 'X' or i < 4500 and 'swapped' or 'called'), r)
        end
        mt.__index = original
        return true
    "#,
    );
}
