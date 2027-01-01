//! Proleptic-Gregorian calendar arithmetic over day counts since 1970-01-01.

#[cfg(not(feature = "hosted"))]
use alloc::string::String;
#[cfg(not(feature = "hosted"))]
use alloc::vec::Vec;

#[inline]
pub fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

/// Days in month `m` (1..=12) of year `y`; 0 for an invalid month.
#[inline]
pub fn days_in_month(y: i64, m: u8) -> u8 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + is_leap(y) as u8,
        _ => 0,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm); `m` may be any month 1..=12.
#[inline]
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `(year, month 1..=12, day 1..=31)` for a day count since 1970-01-01.
#[inline]
pub fn civil_from_days(z: i64) -> (i64, u8, u8) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u8, d as u8)
}

/// ISO weekday of a day count: 1 = Monday .. 7 = Sunday.
#[inline]
pub fn iso_weekday(days: i64) -> i64 {
    // 1970-01-01 was a Thursday (4).
    (days + 3).rem_euclid(7) + 1
}

/// 1-based day of the year.
#[inline]
pub fn day_of_year(y: i64, m: i64, d: i64) -> i64 {
    days_from_civil(y, m, d) - days_from_civil(y, 1, 1) + 1
}

/// `(ISO week number, ISO week-numbering year)`.
pub fn iso_week(y: i64, m: i64, d: i64) -> (i64, i64) {
    let z = days_from_civil(y, m, d);
    let thursday = z + (4 - iso_weekday(z));
    let (ty, _, _) = civil_from_days(thursday);
    ((thursday - days_from_civil(ty, 1, 1)) / 7 + 1, ty)
}

/// Broken-down time like C's `struct tm`, with the full year, a 1-based month, `wday` 0 = Monday
/// and a 1-based `yday` (the conventions of Python's `struct_time`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tm {
    pub year: i64,
    pub mon: i32,
    pub mday: i32,
    pub hour: i32,
    pub min: i32,
    pub sec: i32,
    pub wday: i32,
    pub yday: i32,
    /// Positive in daylight-saving time, 0 outside it, negative when unknown.
    pub isdst: i32,
    /// Seconds east of UTC.
    pub gmtoff: i64,
    /// The zone abbreviation, when known.
    pub zone: Option<String>,
}

impl Tm {
    /// The fields of `sec` seconds since the epoch shifted by `gmtoff` (UTC when 0).
    pub fn from_epoch(sec: i64, gmtoff: i64) -> Tm {
        let local = sec + gmtoff;
        let days = local.div_euclid(86_400);
        let rem = local.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        Tm {
            year: y,
            mon: m as i32,
            mday: d as i32,
            hour: (rem / 3600) as i32,
            min: (rem / 60 % 60) as i32,
            sec: (rem % 60) as i32,
            wday: (iso_weekday(days) - 1) as i32,
            yday: day_of_year(y, m as i64, d as i64) as i32,
            isdst: 0,
            gmtoff,
            zone: None,
        }
    }

    /// Seconds since the epoch of these fields read as UTC (`timegm`); out-of-range fields carry
    /// over like C's `mktime` (month 13 is January of the next year).
    pub fn to_epoch_utc(&self) -> i64 {
        let m0 = self.mon as i64 - 1;
        let y = self.year + m0.div_euclid(12);
        let days = days_from_civil(y, m0.rem_euclid(12) + 1, 1) + self.mday as i64 - 1;
        days * 86_400 + self.hour as i64 * 3600 + self.min as i64 * 60 + self.sec as i64
    }
}

const MONTH_NAMES: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub(crate) const DAY_NAMES: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

pub(crate) fn push_padded(out: &mut String, v: i64, width: usize) {
    let mut digits = [0u8; 20];
    let mut n = v.unsigned_abs();
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    if v < 0 {
        out.push('-');
    }
    for _ in (digits.len() - at)..width {
        out.push('0');
    }
    for &d in &digits[at..] {
        out.push(d as char);
    }
}

fn pattern_has_meridiem(c: &[char]) -> bool {
    (0..c.len()).any(|i| {
        c[i].eq_ignore_ascii_case(&'a') && meridiem_len(&c[i..]) > 0
    })
}

/// The length of the `am/pm`, `ampm` or `a/p` marker at the start of `c`, or 0.
fn meridiem_len(c: &[char]) -> usize {
    let word = |s: &str| c.len() >= s.len() && c.iter().zip(s.chars()).all(|(x, y)| x.to_ascii_lowercase() == y);
    if word("am/pm") {
        5
    } else if word("ampm") {
        4
    } else if word("a/p") {
        3
    } else {
        0
    }
}

/// A time as text by a pattern of letters: `d` day (`ddd`, `dddd` weekday names), `m` month
/// (`mmm`, `mmmm` month names; the minute after `h` or before `s`), `yy`/`yyyy` year, `h` hour,
/// `n` minute, `s` second, `z` milliseconds, `am/pm`, `ampm` and `a/p`, `c` the date and
/// the time, `ddddd` and `dddddd` the short and long date, `t` and `tt` the short and long time.
/// `/` is a `-`, quoted text and other characters stand for themselves. `milli` is the
/// millisecond of the second.
pub fn format_pattern(pattern: &str, tm: &Tm, milli: i64) -> String {
    let mut out = String::new();
    pattern_into(&mut out, pattern, tm, milli, 0);
    out
}

fn pattern_into(out: &mut String, pattern: &str, tm: &Tm, milli: i64, depth: u8) {
    if depth > 2 {
        return;
    }
    let c: Vec<char> = pattern.chars().collect();
    let weekday = ((tm.wday + 1) % 7) as usize;
    let (hour, minute, second) = (i64::from(tm.hour), i64::from(tm.min), i64::from(tm.sec));
    let meridiem = pattern_has_meridiem(&c);
    let (short_date, long_date, short_time, long_time) = ("yyyy-mm-dd", "dddd, d mmmm yyyy", "hh:nn", "hh:nn:ss");
    let mut after_hour = false;
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let lower = ch.to_ascii_lowercase();
        let run = c[i..].iter().take_while(|x| x.to_ascii_lowercase() == lower).count();
        let width = if run >= 2 { 2 } else { 0 };
        match lower {
            '/' => {
                out.push('-');
                i += 1;
                continue;
            }
            ':' => {
                out.push(':');
                i += 1;
                continue;
            }
            '\'' | '"' => {
                let start = i + 1;
                let mut end = start;
                while end < c.len() && c[end] != ch {
                    end += 1;
                }
                out.extend(&c[start..end]);
                i = (end + 1).min(c.len());
                continue;
            }
            'c' => {
                pattern_into(out, short_date, tm, milli, depth + 1);
                if hour != 0 || minute != 0 || second != 0 || milli != 0 {
                    out.push(' ');
                    pattern_into(out, long_time, tm, milli, depth + 1);
                }
                i += 1;
            }
            'd' => {
                match run {
                    1 | 2 => push_padded(out, i64::from(tm.mday), run),
                    3 => out.push_str(&DAY_NAMES[weekday][..3]),
                    4 => out.push_str(DAY_NAMES[weekday]),
                    5 => pattern_into(out, short_date, tm, milli, depth + 1),
                    _ => pattern_into(out, long_date, tm, milli, depth + 1),
                }
                i += run;
            }
            'm' => {
                let mut ahead = i + run;
                while ahead < c.len() && c[ahead] == ':' {
                    ahead += 1;
                }
                let before_seconds = ahead < c.len() && c[ahead].eq_ignore_ascii_case(&'s');
                if after_hour || before_seconds {
                    push_padded(out, minute, width);
                } else {
                    let month = (tm.mon.clamp(1, 12) - 1) as usize;
                    match run {
                        1 | 2 => push_padded(out, i64::from(tm.mon), run),
                        3 => out.push_str(&MONTH_NAMES[month][..3]),
                        _ => out.push_str(MONTH_NAMES[month]),
                    }
                }
                i += run;
            }
            'y' => {
                if run <= 2 {
                    push_padded(out, tm.year % 100, 2);
                } else {
                    push_padded(out, tm.year, 4);
                }
                i += run;
            }
            'h' => {
                push_padded(out, if meridiem { (hour + 11) % 12 + 1 } else { hour }, width);
                i += run;
            }
            'n' => {
                push_padded(out, minute, width);
                i += run;
            }
            's' => {
                push_padded(out, second, width);
                i += run;
            }
            'z' => {
                push_padded(out, milli, if run >= 2 { 3 } else { 0 });
                i += run;
            }
            't' => {
                pattern_into(out, if run == 1 { short_time } else { long_time }, tm, milli, depth + 1);
                i += run;
            }
            'a' => {
                let len = meridiem_len(&c[i..]);
                if len == 0 {
                    out.push('a');
                    i += 1;
                } else {
                    let pm = hour >= 12;
                    let spec: String = c[i..i + len].iter().collect();
                    let word = match (len == 3, pm) {
                        (_, true) if len == 4 => "PM",
                        (_, false) if len == 4 => "AM",
                        (true, true) => "p",
                        (true, false) => "a",
                        (false, true) => "pm",
                        (false, false) => "am",
                    };
                    if len == 4 || spec.starts_with(|x: char| x.is_ascii_uppercase()) {
                        out.extend(word.chars().map(|x| if len == 4 { x } else { x.to_ascii_uppercase() }));
                    } else {
                        out.push_str(word);
                    }
                    i += len;
                }
            }
            _ => {
                out.push(ch);
                i += 1;
                continue;
            }
        }
        after_hour = lower == 'h';
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        let t = Tm::from_epoch(1_710_000_307, 0);
        assert_eq!(format_pattern("yyyy-mm-dd hh:nn:ss", &t, 0), "2024-03-09 16:05:07");
        assert_eq!(format_pattern("d/m/yyyy", &t, 0), "9-3-2024");
        assert_eq!(format_pattern("dddd mmmm", &t, 0), "Saturday March");
    }

    #[test]
    fn round_trip() {
        for z in (-800_000..800_000).step_by(37) {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m as i64, d as i64), z);
            assert!(d <= days_in_month(y, m));
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn weeks() {
        assert_eq!(iso_weekday(0), 4);
        assert_eq!(iso_weekday(days_from_civil(2024, 1, 1)), 1);
        assert_eq!(iso_week(2021, 1, 3), (53, 2020));
        assert_eq!(iso_week(2024, 12, 30), (1, 2025));
        assert_eq!(day_of_year(2024, 12, 31), 366);
        assert!(is_leap(2000) && !is_leap(1900));
    }

    #[test]
    fn broken_down() {
        let t = Tm::from_epoch(1_500_000_000, 0);
        assert_eq!(
            (t.year, t.mon, t.mday, t.hour, t.min, t.sec, t.wday, t.yday),
            (2017, 7, 14, 2, 40, 0, 4, 195)
        );
        assert_eq!(t.to_epoch_utc(), 1_500_000_000);
        assert_eq!(Tm::from_epoch(-1, 0).to_epoch_utc(), -1);
        let t = Tm {
            year: 2023,
            mon: 13,
            mday: 1,
            ..Tm::default()
        };
        assert_eq!(t.to_epoch_utc(), 1_704_067_200);
    }
}
