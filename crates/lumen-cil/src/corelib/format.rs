//! `double` / `float` to text as .NET Core 3.0+ prints them: the shortest digits that read back
//! as the same value, in positional form unless the decimal exponent is out of range, in which
//! case `d.dddE+XX` (the exponent has a sign and at least two digits).

use lumen_common::float::shortest;

/// Digits and decimal point position (value = 0.`digits` x 10^`decpt`) of a finite nonzero `f32`.
fn digits_f32(v: f32) -> (String, i32) {
    let s = format!("{:e}", v.abs());
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    (digits.trim_end_matches('0').to_string(), exp.parse::<i32>().unwrap_or(0) + 1)
}

fn layout(neg: bool, digits: &str, decpt: i32, precision: i32) -> String {
    let digits = if digits.is_empty() { "0" } else { digits };
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if decpt > precision || decpt < -3 {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        out.push('E');
        out.push(if e < 0 { '-' } else { '+' });
        out.push_str(&format!("{:02}", e.abs()));
    } else if decpt <= 0 {
        out.push_str("0.");
        out.push_str(&"0".repeat((-decpt) as usize));
        out.push_str(digits);
    } else if decpt as usize >= digits.len() {
        out.push_str(digits);
        out.push_str(&"0".repeat(decpt as usize - digits.len()));
    } else {
        out.push_str(&digits[..decpt as usize]);
        out.push('.');
        out.push_str(&digits[decpt as usize..]);
    }
    out
}

pub fn format_r8(v: f64) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let d = shortest(v);
    layout(v < 0.0, d.as_str(), d.decpt, 17)
}

pub fn format_r4(v: f32) -> String {
    if v.is_nan() {
        return "NaN".into();
    }
    if v.is_infinite() {
        return if v > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    if v == 0.0 {
        return if v.is_sign_negative() { "-0" } else { "0" }.into();
    }
    let (digits, decpt) = digits_f32(v);
    layout(v < 0.0, &digits, decpt, 9)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles() {
        assert_eq!(format_r8(1.5), "1.5");
        assert_eq!(format_r8(1.0), "1");
        assert_eq!(format_r8(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(format_r8(1e15), "1000000000000000");
        assert_eq!(format_r8(1e17), "1E+17");
        assert_eq!(format_r8(123456789012345.0), "123456789012345");
        assert_eq!(format_r8(0.0001), "0.0001");
        assert_eq!(format_r8(0.00001), "1E-05");
        assert_eq!(format_r8(-2.5e-7), "-2.5E-07");
        assert_eq!(format_r8(f64::NAN), "NaN");
        assert_eq!(format_r8(1.7976931348623157e308), "1.7976931348623157E+308");
    }

    #[test]
    fn floats() {
        assert_eq!(format_r4(1.5), "1.5");
        assert_eq!(format_r4(16777216.0), "16777216");
        assert_eq!(format_r4(0.1), "0.1");
        assert_eq!(format_r4(3.4028235e38), "3.4028235E+38");
    }
}
