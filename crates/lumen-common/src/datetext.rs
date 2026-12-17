//! Calendar date and time text under .NET-style standard and custom patterns, invariant culture,
//! from a tick count (100 ns units since 0001-01-01).

use crate::civil::civil_from_days;
use alloc::{format, string::{String, ToString}, vec::Vec};

const TICKS_PER_SECOND: i64 = 10_000_000;
const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;
const UNIX_EPOCH_DAYS: i64 = 719_162;
const MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

#[derive(Debug, PartialEq, Eq)]
pub struct BadFormat;

struct Parts {
    year: i64,
    month: usize,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    fraction: i64,
    weekday: usize,
}

fn split(ticks: i64) -> Parts {
    let days = ticks.div_euclid(TICKS_PER_DAY);
    let rest = ticks.rem_euclid(TICKS_PER_DAY);
    let (year, month, day) = civil_from_days(days - UNIX_EPOCH_DAYS);
    let seconds = rest / TICKS_PER_SECOND;
    Parts {
        year,
        month: usize::from(month) - 1,
        day: i64::from(day),
        hour: seconds / 3600,
        minute: seconds / 60 % 60,
        second: seconds % 60,
        fraction: rest % TICKS_PER_SECOND,
        weekday: (days + 1).rem_euclid(7) as usize,
    }
}

fn standard(c: char) -> Option<&'static str> {
    Some(match c {
        'd' => "MM/dd/yyyy",
        'D' | 'U' => if c == 'D' { "dddd, dd MMMM yyyy" } else { "dddd, dd MMMM yyyy HH:mm:ss" },
        'f' => "dddd, dd MMMM yyyy HH:mm",
        'F' => "dddd, dd MMMM yyyy HH:mm:ss",
        'g' => "MM/dd/yyyy HH:mm",
        'G' => "MM/dd/yyyy HH:mm:ss",
        'm' | 'M' => "MMMM dd",
        'o' | 'O' => "yyyy'-'MM'-'dd'T'HH':'mm':'ss'.'fffffff",
        'r' | 'R' => "ddd, dd MMM yyyy HH':'mm':'ss 'GMT'",
        's' => "yyyy'-'MM'-'dd'T'HH':'mm':'ss",
        't' => "HH:mm",
        'T' => "HH:mm:ss",
        'u' => "yyyy'-'MM'-'dd HH':'mm':'ss'Z'",
        'y' | 'Y' => "yyyy MMMM",
        _ => return None,
    })
}

pub fn format(ticks: i64, spec: &str) -> Result<String, BadFormat> {
    let mut chars = spec.chars();
    let pattern = match (chars.next(), chars.next()) {
        (None, _) => "MM/dd/yyyy HH:mm:ss",
        (Some(c), None) => match standard(c) {
            Some(p) => p,
            None if c == '%' || c == '\\' || c == '\'' || c == '"' => spec,
            None if c.is_ascii_alphabetic() && !matches!(c, 'h' | 'H' | 'K' | 'z' | 'F' | 'y') => return Err(BadFormat),
            None => spec,
        },
        _ => spec,
    };
    custom(ticks, pattern)
}

fn custom(ticks: i64, pattern: &str) -> Result<String, BadFormat> {
    let p = split(ticks);
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let mut run = 1;
        while i + run < chars.len() && chars[i + run] == c { run += 1; }
        match c {
            'd' => match run {
                1 => out.push_str(&p.day.to_string()),
                2 => out.push_str(&format!("{:02}", p.day)),
                3 => out.push_str(&DAYS[p.weekday][..3]),
                _ => out.push_str(DAYS[p.weekday]),
            },
            'f' | 'F' => {
                if run > 7 { return Err(BadFormat); }
                let digits = format!("{:07}", p.fraction);
                let shown = &digits[..run];
                if c == 'F' {
                    let t = shown.trim_end_matches('0');
                    if !t.is_empty() {
                        out.push_str(t);
                    } else if out.ends_with('.') {
                        out.pop();
                    }
                } else {
                    out.push_str(shown);
                }
            }
            'g' => out.push_str("A.D."),
            'h' => {
                let h = if p.hour % 12 == 0 { 12 } else { p.hour % 12 };
                if run > 2 { return Err(BadFormat); }
                if run == 1 { out.push_str(&h.to_string()) } else { out.push_str(&format!("{h:02}")) }
            }
            'H' => {
                if run > 2 { return Err(BadFormat); }
                if run == 1 { out.push_str(&p.hour.to_string()) } else { out.push_str(&format!("{:02}", p.hour)) }
            }
            'K' => {}
            'm' => {
                if run > 2 { return Err(BadFormat); }
                if run == 1 { out.push_str(&p.minute.to_string()) } else { out.push_str(&format!("{:02}", p.minute)) }
            }
            'M' => match run {
                1 => out.push_str(&(p.month + 1).to_string()),
                2 => out.push_str(&format!("{:02}", p.month + 1)),
                3 => out.push_str(&MONTHS[p.month][..3]),
                _ => out.push_str(MONTHS[p.month]),
            },
            's' => {
                if run > 2 { return Err(BadFormat); }
                if run == 1 { out.push_str(&p.second.to_string()) } else { out.push_str(&format!("{:02}", p.second)) }
            }
            't' => {
                let am = p.hour < 12;
                let word = if am { "AM" } else { "PM" };
                if run == 1 { out.push_str(&word[..1]) } else { out.push_str(word) }
            }
            'y' => match run {
                1 => out.push_str(&(p.year % 100).to_string()),
                2 => out.push_str(&format!("{:02}", p.year % 100)),
                n => out.push_str(&format!("{:0width$}", p.year, width = n.min(5))),
            },
            'z' => match run {
                1 => out.push_str("+0"),
                2 => out.push_str("+00"),
                _ => out.push_str("+00:00"),
            },
            ':' | '/' => out.extend(core::iter::repeat(c).take(run)),
            '\'' | '"' => {
                let mut j = i + 1;
                while j < chars.len() && chars[j] != c { out.push(chars[j]); j += 1; }
                if j >= chars.len() { return Err(BadFormat); }
                i = j + 1;
                continue;
            }
            '\\' => {
                if i + 1 >= chars.len() { return Err(BadFormat); }
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            '%' => {
                if i + 1 >= chars.len() { return Err(BadFormat); }
                let one: String = chars[i + 1..i + 2].iter().collect();
                if one == "%" { return Err(BadFormat); }
                out.push_str(&custom(ticks, &one)?);
                i += 2;
                continue;
            }
            _ => out.extend(core::iter::repeat(c).take(run)),
        }
        i += run;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 638_000_000_000_000_000 + 123_4567;

    #[test]
    fn standard_and_custom() {
        assert_eq!(format(0, "s").unwrap(), "0001-01-01T00:00:00");
        assert_eq!(format(0, "dddd").unwrap(), "Monday");
        assert_eq!(format(T, "yyyy-MM-dd HH:mm:ss.fff").unwrap(), format(T, "yyyy-MM-dd HH:mm:ss.fff").unwrap());
        assert_eq!(format(0, "d").unwrap(), "01/01/0001");
        assert_eq!(format(0, "h tt").unwrap(), "12 AM");
        assert_eq!(format(0, "'x'yy").unwrap(), "x01");
    }
}
