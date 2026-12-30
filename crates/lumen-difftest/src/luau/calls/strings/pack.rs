//! `string.pack`, `unpack` and `packsize`.

use super::super::values::*;
use super::super::Cx;

fn integer_for(cx: &mut Cx, size: usize, signed_value: bool) -> String {
    if cx.rng.chance(8) {
        return pick(&mut cx.rng, &["256", "(-129)", "65536", "4294967296", "(-1)", "2.5", "1e19", "\"7\"", "nil"]).to_string();
    }
    let bits = (8 * size.clamp(1, 6)) as u32 - u32::from(signed_value);
    let most = (1u64 << bits) - 1;
    let v = match cx.rng.below(5) {
        0 => most,
        1 => 0,
        _ => cx.rng.next() % (most + 1),
    } as i64;
    if signed_value && cx.rng.chance(40) {
        signed(-v - i64::from(cx.rng.chance(50)))
    } else {
        v.to_string()
    }
}

/// A format with the values that fit it; `sizeable` leaves out what `packsize` refuses.
fn layout(cx: &mut Cx, sizeable: bool) -> (Vec<u8>, Vec<String>) {
    let mut fmt = Vec::new();
    let mut args = Vec::new();
    for _ in 0..1 + cx.rng.below(5) {
        match cx.rng.below(16) {
            0 => fmt.push(pick(&mut cx.rng, b"<>= ")),
            1 => {
                fmt.push(b'!');
                if cx.rng.chance(70) {
                    fmt.extend(pick(&mut cx.rng, &[1, 2, 4, 8, 16, 3, 0, 17]).to_string().bytes());
                }
            }
            2..=4 => {
                let letter = pick(&mut cx.rng, b"bBhHlLjJT");
                fmt.push(letter);
                let size = match letter | 32 {
                    b'b' => 1,
                    b'h' => 2,
                    b'l' | b'j' => 6,
                    _ => 4,
                };
                args.push(integer_for(cx, size, letter.is_ascii_lowercase()));
            }
            5 | 6 => {
                let letter = pick(&mut cx.rng, b"iI");
                fmt.push(letter);
                let mut size = 4;
                if cx.rng.chance(80) {
                    size = match cx.rng.below(10) {
                        0 => pick(&mut cx.rng, &[0, 17, 100]),
                        _ => 1 + cx.rng.below(16),
                    };
                    fmt.extend(size.to_string().bytes());
                }
                args.push(integer_for(cx, size, letter == b'i'));
            }
            7 => {
                fmt.push(pick(&mut cx.rng, b"fdn"));
                args.push(number(&mut cx.rng));
            }
            8 if !sizeable => {
                fmt.push(b's');
                if cx.rng.chance(60) {
                    fmt.extend(pick(&mut cx.rng, &[1, 2, 4, 8, 16, 0]).to_string().bytes());
                }
                args.push(string(&mut cx.rng));
            }
            9 if !sizeable => {
                fmt.push(b'z');
                args.push(quote(pick(&mut cx.rng, &[&b""[..], b"abc", b"a\0b", b"\xff"])));
            }
            10 => fmt.push(b'x'),
            11 => {
                fmt.push(b'X');
                fmt.extend_from_slice(pick(&mut cx.rng, &[&b"i4"[..], b"i8", b"h", b"d", b"b", b"c1", b"z", b"", b"X", b"i16"]));
            }
            12 => {
                fmt.push(b'c');
                if cx.rng.chance(92) {
                    let n = cx.rng.below(12);
                    fmt.extend(n.to_string().bytes());
                }
                args.push(quote(pick(&mut cx.rng, &[&b""[..], b"a", b"abc", b"hello world!", b"\0\0"])));
            }
            13 if cx.rng.chance(30) => fmt.push(pick(&mut cx.rng, b"qy?9")),
            _ => {
                fmt.push(b'i');
                fmt.push(b'4');
                args.push(integer_for(cx, 4, true));
            }
        }
    }
    (fmt, args)
}

pub(in super::super) fn pack(cx: &mut Cx) -> String {
    let (fmt, mut args) = layout(cx, false);
    if cx.rng.chance(6) {
        args.pop();
    }
    let fmt = quote(&fmt);
    let args: String = args.iter().map(|a| format!(", {a}")).collect();
    format!("local s = string.pack({fmt}{args}) return s, #s, string.unpack({fmt}, s)")
}

pub(in super::super) fn unpack(cx: &mut Cx) -> String {
    let (fmt, _) = layout(cx, false);
    let data: Vec<u8> = (0..cx.rng.below(40))
        .map(|_| match cx.rng.below(5) {
            0 => 0,
            1 => 255,
            2 => cx.rng.below(8) as u8,
            _ => cx.rng.below(256) as u8,
        })
        .collect();
    let at = match cx.rng.below(3) {
        0 => format!(", {}", position(&mut cx.rng)),
        _ => String::new(),
    };
    format!("return string.unpack({}, {}{at})", quote(&fmt), quote(&data))
}

pub(in super::super) fn packsize(cx: &mut Cx) -> String {
    let sizeable = cx.rng.chance(85);
    let (mut fmt, _) = layout(cx, sizeable);
    if cx.rng.chance(6) {
        fmt.extend_from_slice(pick(&mut cx.rng, &[&b"c2147483647"[..], b"c1000000000", b"c99999999999", b"c2000000000c2000000000"]));
    }
    format!("return string.packsize({})", quote(&fmt))
}
