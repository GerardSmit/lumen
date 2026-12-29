//! Number formatting and parsing (`tests/conformance/strconv.luau` plus edge cases).
#![allow(clippy::excessive_precision)]

mod common;
use common::*;
use lumen_luau::number::{
    num_to_string, num_to_text, str_to_integer_lua, str_to_number, str_to_number_base, str_to_number_lua, style,
};
use lumen_luau::Value;

#[test]
fn strconv() {
    let cases: &[(f64, &str)] = &[
        (0.0, "0"),
        (-0.0, "-0"),
        (f64::INFINITY, "inf"),
        (f64::NEG_INFINITY, "-inf"),
        (f64::NAN, "nan"),
        (1.0, "1"),
        (42.0, "42"),
        (-4294967296.0, "-4294967296"),
        (9007199254740991.0, "9007199254740991"),
        (0.5, "0.5"),
        (0.1, "0.1"),
        (-0.17, "-0.17"),
        (std::f64::consts::PI, "3.141592653589793"),
        (1e30, "1e+30"),
        (-1e24, "-1e+24"),
        (5.4536123983019448e-311, "5.453612398302e-311"),
        (5.4834368411298348e-311, "5.48343684113e-311"),
        (4.4154895841930002e-305, "4.415489584193e-305"),
        (1125968630513728.0, "1125968630513728"),
        (3.3951932655938423e-313, "3.3951932656e-313"),
        (1.625, "1.625"),
        (4.9406564584124654e-324, "5e-324"),
        (2.0049288280105384, "2.0049288280105384"),
        (3.0517578125e-05, "0.000030517578125"),
        (1.383544921875, "1.383544921875"),
        (3.0053350932691001, "3.0053350932691"),
        (0.0001373291015625, "0.0001373291015625"),
        (-1.9490628022799998e+289, "-1.94906280228e+289"),
        (-0.00610404721867928, "-0.00610404721867928"),
        (0.00014495849609375, "0.00014495849609375"),
        (0.453125, "0.453125"),
        (-4.2375343999999997e+73, "-4.2375344e+73"),
        (1.3202313930270133e-192, "1.3202313930270133e-192"),
        (3.6984408976312836e+19, "36984408976312840000"),
        (2.0563000527063302, "2.05630005270633"),
        (4.8970527433648997e-260, "4.8970527433649e-260"),
        (1.62890625, "1.62890625"),
        (1.1295093211933533e+65, "1.1295093211933533e+65"),
    ];
    for (x, want) in cases {
        assert_eq!(num_to_string(*x), *want, "{x:e}");
    }
}

#[test]
fn format_boundaries() {
    let cases: &[(f64, &str)] = &[
        (1e21, "1e+21"),
        (1e20, "100000000000000000000"),
        (123456789012345680000.0, "123456789012345680000"),
        (1e-5, "0.00001"),
        (1e-6, "0.000001"),
        (1e-7, "1e-07"),
        (1.5e-7, "1.5e-07"),
        (1e100, "1e+100"),
        (-1e-100, "-1e-100"),
        (1e15, "1000000000000000"),
        (1e16, "10000000000000000"),
        (123.456, "123.456"),
        (-123.0, "-123"),
        (f64::MAX, "1.7976931348623157e+308"),
        (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
        (2f64.powi(53) + 2.0, "9007199254740994"),
    ];
    for (x, want) in cases {
        assert_eq!(num_to_string(*x), *want, "{x:e}");
    }
}

#[test]
fn string_to_number() {
    let cases: &[(&[u8], Option<f64>)] = &[
        (b"10", Some(10.0)),
        (b"  10  ", Some(10.0)),
        (b"\t-1.5e3\n", Some(-1500.0)),
        (b"0x10", Some(16.0)),
        (b"0XfF", Some(255.0)),
        (b"-0x10", Some(-16.0)),
        (b"0x1p4", Some(16.0)),
        (b".5", Some(0.5)),
        (b"5.", Some(5.0)),
        (b"1e", None),
        (b"", None),
        (b"  ", None),
        (b"0x", None),
        (b"1 2", None),
        (b"abc", None),
        (b"0b101", None),
        (b"1_000", None),
        (b"10\0", Some(10.0)),
    ];
    for (src, want) in cases {
        let got = str_to_number(src);
        assert_eq!(got, *want, "{:?}", String::from_utf8_lossy(src));
    }
    assert!(str_to_number(b"nan").is_some_and(f64::is_nan));
    assert_eq!(str_to_number(b"-inf"), Some(f64::NEG_INFINITY));
}

#[test]
fn lua_number_text_and_numerals() {
    for (n, want) in [(0.1 + 0.2, "0.3"), (1e15, "1e+15"), (2f64.powi(53), "9.007199254741e+15"), (-0.0, "-0"), (7.0, "7")] {
        assert_eq!(num_to_text(n, style(true)), want);
        assert_eq!(num_to_text(n, style(false)), num_to_string(n));
    }
    for s in ["nan", "inf", "-inf", "Infinity", "1\0"] {
        assert_eq!(str_to_number_lua(s.as_bytes()), None, "{s}");
    }
    assert_eq!(str_to_number_lua(b" 0x10 "), Some(16.0));
    for (s, base, want) in [("-9", 30, Some(-9.0)), (" +z ", 36, Some(35.0)), ("0x10", 16, None), ("1.5", 10, None), ("- 1", 10, None), ("", 10, None)] {
        assert_eq!(str_to_integer_lua(s.as_bytes(), base), want, "{s}");
    }
}

#[test]
fn tonumber_bases() {
    assert_eq!(str_to_number_base(b"101", 2), Some(5.0));
    assert_eq!(str_to_number_base(b"ff", 16), Some(255.0));
    assert_eq!(str_to_number_base(b"0xff", 16), Some(255.0));
    assert_eq!(str_to_number_base(b"zz", 36), Some(1295.0));
    assert_eq!(str_to_number_base(b"  7  ", 8), Some(7.0));
    assert_eq!(str_to_number_base(b"8", 8), None);
    assert_eq!(str_to_number_base(b"", 10), None);
    let rt = &mut rt();
    check(&ok(rt, "tonumber", &[s("10"), n(2.0)]), &[n(2.0)]);
    check(&ok(rt, "tonumber", &[s(" 0x10 ")]), &[n(16.0)]);
    check(&ok(rt, "tonumber", &[s("z")]), &[Value::Nil]);
    check(&ok(rt, "tonumber", &[n(5.0)]), &[n(5.0)]);
    check(&ok(rt, "tonumber", &[Value::Bool(true)]), &[Value::Nil]);
    assert_eq!(err(rt, "tonumber", &[s("1"), n(99.0)]), "invalid argument #2 to 'tonumber' (base out of range)");
    assert_eq!(err(rt, "tonumber", &[]), "missing argument #1");
}

#[test]
fn tostring_values() {
    let rt = &mut rt();
    check(&ok(rt, "tostring", &[Value::Nil]), &[s("nil")]);
    check(&ok(rt, "tostring", &[n(12.0)]), &[s("12")]);
    check(&ok(rt, "tostring", &[n(1234567890123.0)]), &[s("1234567890123")]);
    check(&ok(rt, "tostring", &[s(b"\0")]), &[s(b"\0")]);
    check(&ok(rt, "tostring", &[Value::Bool(false)]), &[s("false")]);
    let v = Value::Vector(lumen_luau::value::Vec3::new(1.0, 2.5, -0.0));
    check(&ok(rt, "tostring", &[v]), &[s("1, 2.5, -0")]);
    let t = text(&ok1(rt, "tostring", &[global(rt, "string")]));
    assert!(t.starts_with("table: 0x") && t.len() == "table: 0x".len() + 16, "{t}");
    let f = text(&ok1(rt, "tostring", &[global(rt, "print")]));
    assert!(f.starts_with("function: 0x"), "{f}");
    assert_eq!(err(rt, "tostring", &[]), "missing argument #1");
}

#[test]
fn arithmetic() {
    use lumen_luau::ops::{arith, num_idiv, num_mod};
    use lumen_luau::table::Tm;
    assert_eq!(num_mod(5.0, 3.0), 2.0);
    assert_eq!(num_mod(-5.0, 3.0), 1.0);
    assert_eq!(num_mod(5.0, -3.0), -1.0);
    assert!(num_mod(5.0, 0.0).is_nan());
    assert_eq!(num_idiv(7.0, 2.0), 3.0);
    assert_eq!(num_idiv(-7.0, 2.0), -4.0);
    let rt = &mut rt();
    check(&[arith(rt, Tm::Add, &s("10"), &n(1.0)).unwrap()], &[n(11.0)]);
    check(&[arith(rt, Tm::Pow, &n(2.0), &s("0x3")).unwrap()], &[n(8.0)]);
    assert_eq!(
        arith(rt, Tm::Add, &n(1.0), &s("x")).unwrap_err().message(),
        "attempt to perform arithmetic (add) on number and string"
    );
    assert_eq!(
        arith(rt, Tm::Mul, &Value::Nil, &n(1.0)).unwrap_err().message(),
        "attempt to perform arithmetic (mul) on nil and number"
    );
    let v = Value::Vector(lumen_luau::value::Vec3::new(1.0, 2.0, 3.0));
    let r = arith(rt, Tm::Mul, &v, &n(2.0)).unwrap();
    check(&ok(rt, "tostring", &[r]), &[s("2, 4, 6")]);
    let r = arith(rt, Tm::Div, &n(6.0), &v).unwrap();
    check(&ok(rt, "tostring", &[r]), &[s("6, 3, 2")]);
}

#[test]
fn math_extrema_keep_first_on_ties_and_unordered_inputs() {
    let rt = &mut rt();
    for op in ["math.min", "math.max"] {
        let x = ok1(rt, op, &[n(-0.0), n(0.0)]).as_num().unwrap();
        assert_eq!(x.to_bits(), (-0.0_f64).to_bits());
        assert_eq!(ok1(rt, op, &[n(1.0), n(f64::NAN)]).as_num(), Some(1.0));
        assert!(ok1(rt, op, &[n(f64::NAN), n(1.0)]).as_num().unwrap().is_nan());
    }
}

#[test]
fn math_and_bit32() {
    let rt = &mut rt();
    check(&ok(rt, "math.floor", &[n(-1.5)]), &[n(-2.0)]);
    check(&ok(rt, "math.max", &[n(1.0), n(5.0), n(3.0)]), &[n(5.0)]);
    check(&ok(rt, "math.min", &[n(4.0), n(-1.0)]), &[n(-1.0)]);
    check(&ok(rt, "math.modf", &[n(3.7)]), &[n(3.0), n(3.7 - 3.0)]);
    check(&ok(rt, "math.frexp", &[n(8.0)]), &[n(0.5), n(4.0)]);
    check(&ok(rt, "math.ldexp", &[n(0.5), n(4.0)]), &[n(8.0)]);
    check(&ok(rt, "math.clamp", &[n(5.0), n(1.0), n(3.0)]), &[n(3.0)]);
    check(&ok(rt, "math.sign", &[n(-2.0)]), &[n(-1.0)]);
    check(&ok(rt, "math.round", &[n(2.5)]), &[n(3.0)]);
    check(&ok(rt, "math.round", &[n(-2.5)]), &[n(-3.0)]);
    check(&ok(rt, "math.log", &[n(8.0), n(2.0)]), &[n(3.0)]);
    check(&ok(rt, "math.noise", &[n(0.5), n(0.5), n(0.5)]), &[n(-0.25)]);
    check(&ok(rt, "math.noise", &[n(1.0)]), &[n(0.0)]);
    assert_eq!(err(rt, "math.clamp", &[n(1.0), n(3.0), n(1.0)]), "invalid argument #3 to 'clamp' (max must be greater than or equal to min)");
    assert_eq!(err(rt, "math.max", &[n(1.0), s("x")]), "invalid argument #2 to 'max' (number expected, got string)");
    assert_eq!(err(rt, "math.floor", &[]), "missing argument #1 to 'floor' (number expected)");
    ok(rt, "math.randomseed", &[n(42.0)]);
    let a = ok1(rt, "math.random", &[n(1.0), n(100.0)]);
    ok(rt, "math.randomseed", &[n(42.0)]);
    let b = ok1(rt, "math.random", &[n(1.0), n(100.0)]);
    check(std::slice::from_ref(&a), &[b]);
    let x = a.as_num().unwrap();
    assert!((1.0..=100.0).contains(&x) && x.fract() == 0.0);
    let r = ok1(rt, "math.random", &[]).as_num().unwrap();
    assert!((0.0..1.0).contains(&r));
    assert_eq!(err(rt, "math.random", &[n(0.0)]), "invalid argument #1 to 'random' (interval is empty)");
    check(&[global(rt, "math.pi"), global(rt, "math.huge")], &[n(std::f64::consts::PI), n(f64::INFINITY)]);

    check(&ok(rt, "bit32.band", &[n(0xff.into()), n(0x0f.into())]), &[n(15.0)]);
    check(&ok(rt, "bit32.bor", &[n(1.0), n(2.0), n(4.0)]), &[n(7.0)]);
    check(&ok(rt, "bit32.bxor", &[]), &[n(0.0)]);
    check(&ok(rt, "bit32.band", &[]), &[n(4294967295.0)]);
    check(&ok(rt, "bit32.bnot", &[n(0.0)]), &[n(4294967295.0)]);
    check(&ok(rt, "bit32.bnot", &[n(-1.0)]), &[n(0.0)]);
    check(&ok(rt, "bit32.lshift", &[n(1.0), n(31.0)]), &[n(2147483648.0)]);
    check(&ok(rt, "bit32.lshift", &[n(1.0), n(32.0)]), &[n(0.0)]);
    check(&ok(rt, "bit32.rshift", &[n(-1.0), n(28.0)]), &[n(15.0)]);
    check(&ok(rt, "bit32.rshift", &[n(1.0), n(-1.0)]), &[n(2.0)]);
    check(&ok(rt, "bit32.arshift", &[n(-256.0), n(4.0)]), &[n(4294967280.0)]);
    check(&ok(rt, "bit32.arshift", &[n(-1.0), n(40.0)]), &[n(4294967295.0)]);
    check(&ok(rt, "bit32.lrotate", &[n(0x80000001u32 as f64), n(1.0)]), &[n(3.0)]);
    check(&ok(rt, "bit32.rrotate", &[n(3.0), n(1.0)]), &[n(0x80000001u32 as f64)]);
    check(&ok(rt, "bit32.extract", &[n(0xf0.into()), n(4.0), n(4.0)]), &[n(15.0)]);
    check(&ok(rt, "bit32.replace", &[n(0.0), n(5.0), n(8.0), n(3.0)]), &[n(1280.0)]);
    check(&ok(rt, "bit32.countlz", &[n(1.0)]), &[n(31.0)]);
    check(&ok(rt, "bit32.countrz", &[n(0.0)]), &[n(32.0)]);
    check(&ok(rt, "bit32.byteswap", &[n(0x01020304.into())]), &[n(0x04030201u32 as f64)]);
    check(&ok(rt, "bit32.btest", &[n(1.0), n(2.0)]), &[Value::Bool(false)]);
    check(&ok(rt, "bit32.band", &[n(2f64.powi(32) + 5.0)]), &[n(5.0)]);
    assert_eq!(err(rt, "bit32.extract", &[n(1.0), n(30.0), n(4.0)]), "trying to access non-existent bits");
    assert_eq!(err(rt, "bit32.extract", &[n(1.0), n(-1.0)]), "invalid argument #2 to 'extract' (field cannot be negative)");
    assert_eq!(err(rt, "bit32.band", &[n(1.0), s("x")]), "invalid argument #2 to 'band' (number expected, got string)");
}

#[test]
fn utf8_lib() {
    let rt = &mut rt();
    check(&ok(rt, "utf8.char", &[n(72.0), n(0x20ac.into()), n(0x10ffff.into())]), &[s("H\u{20ac}\u{10ffff}")]);
    assert_eq!(err(rt, "utf8.char", &[n(0x110000.into())]), "invalid argument #1 to 'char' (value out of range)");
    check(&ok(rt, "utf8.len", &[s("h\u{e9}llo")]), &[n(5.0)]);
    check(&ok(rt, "utf8.len", &[s(b"ab\xffc")]), &[Value::Nil, n(3.0)]);
    check(&ok(rt, "utf8.len", &[s(b"\xed\xa0\x80")]), &[Value::Nil, n(1.0)]);
    check(&ok(rt, "utf8.codepoint", &[s("h\u{e9}"), n(1.0), n(-1.0)]), &[n(104.0), n(233.0)]);
    assert_eq!(err(rt, "utf8.codepoint", &[s(b"\xff")]), "invalid UTF-8 code");
    check(&ok(rt, "utf8.offset", &[s("a\u{e9}b"), n(3.0)]), &[n(4.0)]);
    check(&ok(rt, "utf8.offset", &[s("a\u{e9}b"), n(-1.0)]), &[n(4.0)]);
    check(&ok(rt, "utf8.offset", &[s("a\u{e9}b"), n(0.0), n(3.0)]), &[n(2.0)]);
    check(&ok(rt, "utf8.offset", &[s("a\u{e9}b"), n(5.0)]), &[Value::Nil]);
    assert_eq!(err(rt, "utf8.offset", &[s("a\u{e9}b"), n(1.0), n(3.0)]), "initial position is a continuation byte");
    let r = ok(rt, "utf8.codes", &[s("a\u{e9}")]);
    let mut got = Vec::new();
    let mut ctl = r[2].clone();
    loop {
        let step = rt.call(&r[0], &[r[1].clone(), ctl.clone()]).unwrap();
        if step.is_empty() {
            break;
        }
        got.push((step[0].as_num().unwrap(), step[1].as_num().unwrap()));
        ctl = step[0].clone();
    }
    assert_eq!(got, [(1.0, 97.0), (2.0, 233.0)]);
    check(&[global(rt, "utf8.charpattern")], &[s(b"[\0-\x7F\xC2-\xF4][\x80-\xBF]*")]);
}

#[test]
fn buffer_lib() {
    let rt = &mut rt();
    let b = ok1(rt, "buffer.create", &[n(16.0)]);
    ok(rt, "buffer.writei32", &[b.clone(), n(0.0), n(-2.0)]);
    check(&ok(rt, "buffer.readi32", &[b.clone(), n(0.0)]), &[n(-2.0)]);
    check(&ok(rt, "buffer.readu32", &[b.clone(), n(0.0)]), &[n(4294967294.0)]);
    ok(rt, "buffer.writef64", &[b.clone(), n(8.0), n(1.25)]);
    check(&ok(rt, "buffer.readf64", &[b.clone(), n(8.0)]), &[n(1.25)]);
    check(&ok(rt, "buffer.readu8", &[b.clone(), n(0.0)]), &[n(254.0)]);
    assert_eq!(err(rt, "buffer.readf64", &[b.clone(), n(9.0)]), "buffer access out of bounds");
    assert_eq!(err(rt, "buffer.readu8", &[b.clone(), n(-1.0)]), "buffer access out of bounds");
    ok(rt, "buffer.writestring", &[b.clone(), n(1.0), s("hello"), n(3.0)]);
    check(&ok(rt, "buffer.readstring", &[b.clone(), n(1.0), n(3.0)]), &[s("hel")]);
    ok(rt, "buffer.fill", &[b.clone(), n(0.0), n(0x41.into()), n(2.0)]);
    check(&ok(rt, "buffer.readstring", &[b.clone(), n(0.0), n(3.0)]), &[s("AAe")]);
    check(&ok(rt, "buffer.len", std::slice::from_ref(&b)), &[n(16.0)]);
    let c = ok1(rt, "buffer.fromstring", &[s("xyz")]);
    ok(rt, "buffer.copy", &[b.clone(), n(13.0), c.clone()]);
    check(&ok(rt, "buffer.readstring", &[b.clone(), n(13.0), n(3.0)]), &[s("xyz")]);
    check(&ok(rt, "buffer.tostring", &[c]), &[s("xyz")]);
    let z = ok1(rt, "buffer.create", &[n(4.0)]);
    ok(rt, "buffer.writebits", &[z.clone(), n(3.0), n(5.0), n(0x1f.into())]);
    check(&ok(rt, "buffer.readu8", &[z.clone(), n(0.0)]), &[n(0xf8u8.into())]);
    check(&ok(rt, "buffer.readbits", &[z.clone(), n(3.0), n(5.0)]), &[n(31.0)]);
    assert_eq!(err(rt, "buffer.readbits", &[z.clone(), n(0.0), n(33.0)]), "bit count is out of range of [0; 32]");
    assert_eq!(err(rt, "buffer.len", &[s("x")]), "invalid argument #1 to 'len' (buffer expected, got string)");
    check(&ok(rt, "typeof", &[z]), &[s("buffer")]);
}

#[test]
fn vector_lib() {
    use lumen_luau::value::Vec3;
    let rt = &mut rt();
    let v = ok1(rt, "vector.create", &[n(3.0), n(4.0)]);
    check(std::slice::from_ref(&v), &[Value::Vector(Vec3::new(3.0, 4.0, 0.0))]);
    check(&ok(rt, "vector.magnitude", std::slice::from_ref(&v)), &[n(5.0)]);
    let u = Value::Vector(Vec3::new(1.0, 0.0, 0.0));
    let w = Value::Vector(Vec3::new(0.0, 1.0, 0.0));
    check(&ok(rt, "vector.cross", &[u.clone(), w.clone()]), &[Value::Vector(Vec3::new(0.0, 0.0, 1.0))]);
    check(&ok(rt, "vector.dot", &[u.clone(), w.clone()]), &[n(0.0)]);
    check(&ok(rt, "vector.max", &[u.clone(), w.clone()]), &[Value::Vector(Vec3::new(1.0, 1.0, 0.0))]);
    check(&[global(rt, "vector.one")], &[Value::Vector(Vec3::new(1.0, 1.0, 1.0))]);
    check(&[lumen_luau::ops::index(rt, &v, &s("y")).unwrap()], &[n(4.0)]);
    check(&[lumen_luau::ops::index(rt, &v, &s("X")).unwrap()], &[n(3.0)]);
    assert_eq!(lumen_luau::ops::index(rt, &v, &s("w")).unwrap_err().message(), "attempt to index vector with 'w'");
    assert_eq!(err(rt, "vector.create", &[n(1.0)]), "missing argument #2 to 'create' (number expected)");
    assert_eq!(err(rt, "vector.dot", &[u, n(1.0)]), "invalid argument #2 to 'dot' (vector expected, got number)");
}

#[test]
fn random_and_bit32_are_the_same_in_a_hot_loop() {
    let mut rt = rt();
    let src = r#"
        local function r0() local r = math.random() return r end
        local function r1(a) local r = math.random(a) return r end
        local function r2(a, b) local r = math.random(a, b) return r end
        local function none() local a, o, x, t = bit32.band(), bit32.bor(), bit32.bxor(), bit32.btest() return a, o, x, t end
        local function one(v) local a = bit32.band(v) local o = bit32.bor(v) local x = bit32.bxor(v) local t = bit32.btest(v) return a, o, x, t end
        local function band0() local r = bit32.band() return r end
        local function bor0() local r = bit32.bor() return r end
        local function bxor0() local r = bit32.bxor() return r end
        local function btest0() local r = bit32.btest() return r end
        local function many()
            local a = bit32.band(1023, 511, 255, 127, 63, 31, 15, 7, 7, 7, 7, 5)
            local o = bit32.bor(1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048)
            local x = bit32.bxor(1, 2, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048, 1)
            return a, o, x
        end
        local function message(ok, e) assert(not ok, e) return (string.gsub(e, '^.-:%d+: ', '')) end
        for i = 1, 3000 do
            local r = r0()
            assert(r >= 0 and r < 1)
            r = r1(5)
            assert(r >= 1 and r <= 5 and r % 1 == 0)
            r = r2(-3, 3)
            assert(r >= -3 and r <= 3 and r % 1 == 0)
            assert(r2(7, 7) == 7 and r1(1) == 1)
            assert(band0() == 4294967295 and bor0() == 0 and bxor0() == 0 and btest0() == true)
            local a, o, x, t = none()
            assert(a == 4294967295 and o == 0 and x == 0 and t == true)
            a, o, x, t = one(6)
            assert(a == 6 and o == 6 and x == 6 and t == true)
            a, o, x = many()
            assert(a == 5 and o == 4095 and x == 4094)
        end
        local e0 = message(pcall(function() return math.random(0) end))
        local e2 = message(pcall(function() return math.random(2, 1) end))
        local eb = message(pcall(function() return bit32.band(1, 'x') end))
        local function band2(a, b) local r = bit32.band(a, b) return r end
        for i = 1, 3000 do
            assert(message(pcall(r1, 0)) == e0, e0)
            assert(message(pcall(r2, 2, 1)) == e2, e2)
            assert(message(pcall(band2, 1, 'x')) == eb, eb)
        end
        return true
    "#;
    let f = rt.load(src.as_bytes(), "=t").unwrap_or_else(|e| panic!("{}", e.message()));
    let got = rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
    check(&got, &[Value::Bool(true)]);
}
