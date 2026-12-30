//! Differences from the reference programs that are no mistakes: Lumen gives more than Lua 5.2 on
//! purpose (`docs/languages/luau.md`), has other limits, or C leaves the result to the machine.

use super::Flavor;

struct Accepted {
    flavor: Option<Flavor>,
    /// What the label of the case starts with.
    label: &'static str,
    /// What Lumen's outcome contains.
    lumen: &'static str,
    /// What the reference's outcome contains.
    other: &'static str,
    /// What the source of the case contains.
    source: &'static str,
}

impl Accepted {
    const fn on(self, source: &'static str) -> Self { Self { source, ..self } }
}

const fn lua52(label: &'static str, lumen: &'static str, other: &'static str) -> Accepted {
    Accepted { flavor: Some(Flavor::Lua52), label, lumen, other, source: "" }
}

const fn luau(label: &'static str, lumen: &'static str, other: &'static str) -> Accepted {
    Accepted { flavor: Some(Flavor::Luau), label, lumen, other, source: "" }
}

static ACCEPTED: &[Accepted] = &[
    // Limits of the reference's compiler that Lumen does not have.
    lua52("", "ok", "too many C levels"),
    lua52("deep", "Exceeded allowed recursion depth", "ok"),
    luau("deep for", "Out of local registers", "Out of registers"),
    luau("deep", "Out of registers", "ok"),
    lua52("", "ok", "function or expression too complex"),
    lua52("", "ok", "control structure too long"),
    lua52("wide", "ran", "too many local variables (limit is 32767)"),
    lua52("wide", "ran", "too many C levels"),
    lua52("wide", "ran", "function or expression too complex"),
    lua52("wide", "ran", "control structure too long"),
    lua52("wide", "ran", "too many labels/gotos (limit is 32767)"),
    luau("wide", "ran", "Exceeded closure limit"),
    luau("wide", "ran", "Exceeded jump distance limit"),
    luau("wide", "ran", "Out of registers when trying to allocate"),
    // Numbers of 32 bits leave their range between two operations, unless one operation does both.
    luau("vector.", "inf", "e+38").on("1e38"),
    luau("vector.angle", "1: string", "1: string").on("1e38"),
    luau("vector.", "nan", "inf").on("1e38"),
    // The sum of a position and a huge width leaves the range of an int.
    luau("bit32.extract", "trying to access non-existent bits", "1: number"),
    luau("bit32.replace", "trying to access non-existent bits", "1: number"),
    luau("", "ok", "Out of registers when trying to allocate"),
    luau("", "ok", "Exceeded return count limit"),
    luau("", "ok", "Exceeded jump distance limit"),
    luau("", "Out of registers when trying to allocate", "Out of registers when trying to allocate"),
    // `%x` and its like take negative numbers and fractions.
    lua52("string.format", "1: string", "number in proper range"),
    // Coroutines yield out of the callbacks of `string.gsub` and `table.sort`.
    lua52("yield across", "1: ", "attempt to yield across a C-call boundary"),
    lua52("yield across", "number 1 = true", "attempt to yield across a C-call boundary"),
    lua52("coroutine.yield", "1: ", "attempt to yield across a C-call boundary"),
    lua52("coroutine.yield", "number 1 = true", "attempt to yield across a C-call boundary"),
    // They do not yield out of metamethods.
    lua52("yield across", "attempt to yield across metamethod", ""),
    lua52("coroutine.yield", "attempt to yield across metamethod", ""),
    // The bounds of `math.random` are whole numbers.
    lua52("math.random", "number", "interval is empty"),
    lua52("os.date", "1: string", "invalid conversion specifier"),
    // The C library of macOS gives the offset of the local time for UTC too.
    Accepted { flavor: None, label: "os.date", lumen: "+0000", other: "1: string", source: "\"!" },
    // C does not define what a number out of its range is as a `time_t`.
    lua52("os.difftime", "1: number", "e+18"),
    luau("os.difftime", "1: number", "e+18"),
    // Frames are listed in Luau's way.
    lua52("debug.traceback", "1: string", "stack traceback:"),
    // `%q` takes booleans and `nil`, as later versions do.
    lua52("string.format", "1: string", "string expected, got nil"),
    lua52("string.format", "1: string", "string expected, got boolean"),
    // `for` walks a table without a function, as in Luau.
    lua52("iteration", "1: {", "attempt to call a table value"),
    // `ipairs` asks `__index`, as later versions do.
    lua52("ipairs", "number 4", "").on("__index = {4, 5}"),
    lua52("debug.upvalueid", "false", "true"),
    // A value that refers to its weak key keeps it, other than in the ephemeron tables of Lua 5.2.
    lua52("weak", "tabletable", "1: {}").on("{__mode = \"k\"}) w[kept] = kept kept = nil"),
    // The program `luau` replaces the function by one that knows only two options.
    luau("collectgarbage", "", "collectgarbage must be called with 'count' or 'collect'"),
    // Messages are text, so bytes that are not UTF-8 are replaced.
    luau("bytes", "\\239\\191\\189", "error: "),
    luau("mutation", "\\239\\191\\189", "error: "),
    luau("tokens", "\\239\\191\\189", "error: "),
    // The position depends on how the call was compiled.
    luau("table.create", "table overflow", "table overflow"),
    // What a suspended coroutine called last is known by name only.
    luau("debug.info", "nil", "function"),
    // The start of a string inside `{}` goes on with the outer one there.
    luau("", "Malformed interpolated string, got `", ""),
    luau("", "Malformed interpolated string; did", "Malformed interpolated string; did"),
    luau("mutation", "Malformed interpolated string, got", "Malformed interpolated string, got"),
    // Labels are read in every chunk.
    luau("", "ok", "got '::'"),
    luau("mutation", "error: ", "got '::'"),
    luau("tokens", "error: ", "got '::'"),
    luau("", "got Unicode character U+", "(did you mean '"),
    luau("xpcall", "missing argument #2 to 'xpcall'", "invalid argument #2 to 'xpcall'"),
    // `a :: T` is a value with its type.
    lua52("mutation", "ok", "'::' expected near"),
    lua52("mutation", "ok", "expected near '::'"),
    lua52("tokens", "ok", "'::' expected near"),
    lua52("tokens", "ok", "expected near '::'"),
    // Escapes that only Luau reads.
    lua52("load", "", "invalid escape sequence"),
];

/// Whether Lua 5.2 stopped reading the changed source on `line` at something that only Luau has.
fn stopped_at_luau(line: &str, other: &str) -> bool {
    if other.contains("invalid escape sequence") || other.contains("malformed number") {
        return ["\\\\u", "\\\\z", "0b", "0B", "_"].iter().any(|w| line.contains(w));
    }
    let Some(near) = other.split_once("near ").and_then(|(_, near)| near.split(['\u{2}']).next()) else {
        return false;
    };
    let near = near.trim_matches('\'');
    // New lines and quotes are escaped in the source as in the message.
    let line = line.replace("\\010", " ");
    match near {
        "`" | "@" | "if" => true,
        ":" | "<" | "?" | "&" | "|" => line.contains(near),
        "+" | "-" | "*" | "/" | "%" | "^" | ".." => line.contains(&format!("{near}=")) || near == "/" && line.contains("//"),
        _ => ["continue", "type", "export", "const"].iter().any(|word| {
            line.contains(&format!("{word} {near}")) || near == "<eof>" && line.contains(&format!("{word}\""))
        }),
    }
}

/// Whether an outcome has what a rule names. `ok` is all of it.
fn has(outcome: &str, part: &str) -> bool {
    if part == "ok" { outcome == part } else { outcome.contains(part) }
}

/// Whether the outcomes of the case on the source line `line` may differ as they do.
pub fn accepted(flavor: Flavor, label: &str, line: &str, lumen: &str, other: &str) -> bool {
    let listed = ACCEPTED.iter().any(|a| {
        a.flavor.is_none_or(|f| f == flavor)
            && label.starts_with(a.label)
            && has(lumen, a.lumen)
            && has(other, a.other)
            && line.contains(a.source)
    });
    let changed = ["mutation", "tokens", "bytes"].iter().any(|l| label.starts_with(l));
    let extended = flavor == Flavor::Lua52
        && changed
        && lumen == "ok"
        && other.starts_with("error")
        && stopped_at_luau(line, other);
    // C ends a string at its first zero byte, and rounds halves down in `%a` on macOS.
    let formatted = flavor == Flavor::Lua52
        && label.starts_with("string.format")
        && lumen.starts_with("1: string")
        && other.starts_with("1: string")
        && (line.contains("\\000") || hexadecimal_float(line));
    // The sign of nan is printed by some C libraries only.
    let unsigned = |text: &str| text.replace(['+', ' '], "").to_ascii_lowercase();
    let not_a_number = label.starts_with("string.format")
        && lumen.to_ascii_lowercase().contains("nan")
        && unsigned(lumen) == unsigned(other);
    let remainder = flavor == Flavor::Luau && label.starts_with("op %") && nearly_equal(lumen, other, 1e-10 * largest(line));
    listed || extended || formatted || not_a_number || remainder || (flavor == Flavor::Luau && fused(label) && nearly_equal(lumen, other, smallest(label)))
}

/// Whether a format on `line` has `%a` or `%A` with a precision.
fn hexadecimal_float(line: &str) -> bool {
    line.split('%').skip(1).any(|form| {
        let form = form.trim_start_matches(['-', '+', ' ', '#', '0']).trim_start_matches(|c: char| c.is_ascii_digit());
        let precise = form.strip_prefix('.').map(|p| p.trim_start_matches(|c: char| c.is_ascii_digit()));
        precise.is_some_and(|p| p.starts_with(['a', 'A']))
    })
}

/// Whether the reference computes these with fused multiply-add, where the build decides about the
/// last bits.
fn fused(label: &str) -> bool {
    ["math.lerp", "math.map", "math.noise", "vector.", "op %", "op * vector"]
        .iter()
        .any(|l| label.starts_with(l))
}

/// Smaller numbers than this lose digits, as what `math.noise` adds up is about 1 and has 24 bits.
fn smallest(label: &str) -> f64 {
    if label.starts_with("math.noise") { 0.05 } else { 1e-6 }
}

/// The largest number in the source of a case: what is lost of it can be all of a remainder.
fn largest(line: &str) -> f64 {
    let words = line.split(|c: char| !c.is_ascii_alphanumeric() && c != '.');
    words.filter_map(|word| word.parse::<f64>().ok()).filter(|n| n.is_finite()).fold(0.0, f64::max)
}

/// Whether two texts are the same but for the last digits of numbers, from `smallest` up.
fn nearly_equal(a: &str, b: &str, smallest: f64) -> bool {
    let (mut a, mut b) = (a, b);
    loop {
        let ((text_a, number_a, rest_a), (text_b, number_b, rest_b)) = (split_number(a), split_number(b));
        if text_a != text_b {
            return false;
        }
        match (number_a, number_b) {
            (None, None) => return true,
            (Some(x), Some(y)) if x == y || (x - y).abs() <= 1e-5 * x.abs().max(y.abs()).max(smallest) => {}
            _ => return false,
        }
        (a, b) = (rest_a, rest_b);
    }
}

/// The text up to the first number, the number, and what follows.
fn split_number(text: &str) -> (&str, Option<f64>, &str) {
    let bytes = text.as_bytes();
    let part = |c: u8| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'+' | b'-');
    let mut from = 0;
    while let Some(at) = bytes[from..].iter().position(|c| c.is_ascii_digit() || *c == b'-').map(|n| from + n) {
        let len = bytes[at..].iter().position(|&c| !part(c)).unwrap_or(bytes.len() - at);
        if let Ok(n) = text[at..at + len].parse() {
            return (&text[..at], Some(n), &text[at + len..]);
        }
        from = at + len;
    }
    (text, None, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_may_differ_in_their_last_digits() {
        assert!(nearly_equal("1: number 0.30000000000000004", "1: number 0.3", 1e-6));
        assert!(nearly_equal("vector 1 -2.5 nan", "vector 1 -2.4999999999 nan", 1e-6));
        assert!(!nearly_equal("1: number 1", "1: number 2", 1e-6));
        assert!(!nearly_equal("1: number 1", "1: string 1", 1e-6));
        assert!(!nearly_equal("1: number 1", "2: number 1, nil", 1e-6));
    }

    #[test]
    fn a_remainder_loses_the_last_digits_of_its_operands() {
        let line = "case(1, \"op % number number\", function() local a = 1e100 return a % 3.7 end)";
        assert!(accepted(Flavor::Luau, "op % number number", line, "1: number 0", "1: number 4.9e+83"));
        assert!(!accepted(Flavor::Luau, "op % number number", line, "1: number 0", "1: number 4.9e+90"));
        assert!(!accepted(Flavor::Luau, "op % number number", "return 7 % 4", "1: number 0", "1: number 3"));
    }

    #[test]
    fn rules_name_their_flavor_and_label() {
        let range = "error: bad argument #2 to 'format' (not a non-negative number in proper range)";
        assert!(accepted(Flavor::Lua52, "string.format %x", "", "1: string \"ff\"", range));
        assert!(!accepted(Flavor::Luau, "string.format %x", "", "1: string \"ff\"", range));
        assert!(!accepted(Flavor::Lua52, "string.rep", "", "1: string \"ff\"", range));
        assert!(!accepted(Flavor::Lua52, "tokens", "compile(\"goto s\")", "ok", "error: x"));
    }
}
