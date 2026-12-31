//! Points in time as a count of milliseconds since the epoch in a double, NaN for none: their
//! calendar fields, their texts, and reading them from text. The calendar is the proleptic
//! Gregorian one, and every day has 86,400 seconds.

use crate::civil::{civil_from_days, days_from_civil, push_padded};
use alloc::string::String;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// How far from the epoch a point in time can be.
const FARTHEST: f64 = 8.64e15;

const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// The fields of a point in time. The months count from 0 and the weekdays from Sunday.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fields {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub milli: i64,
    pub weekday: i64,
}

impl Fields {
    pub fn of(t: f64) -> Self {
        let ms = t as i64;
        let (year, month, day) = civil_from_days(ms.div_euclid(DAY));
        let [hour, minute, second, milli, weekday] = [3, 4, 5, 6, 7].map(|which| within_day(ms, which));
        Self { year, month: i64::from(month) - 1, day: i64::from(day), hour, minute, second, milli, weekday }
    }

    /// The fields in the order that [`from_fields`] takes them.
    pub fn numbers(self) -> [f64; 7] {
        [self.year, self.month, self.day, self.hour, self.minute, self.second, self.milli].map(|n| n as f64)
    }
}

/// The hour (3), minute, second, millisecond or weekday (7).
#[inline]
fn within_day(ms: i64, which: u8) -> i64 {
    match which {
        3 => ms.rem_euclid(DAY) / HOUR,
        4 => ms.rem_euclid(HOUR) / 60_000,
        5 => ms.rem_euclid(60_000) / 1000,
        6 => ms.rem_euclid(1000),
        // The epoch was a Thursday.
        _ => (ms.div_euclid(DAY) + 4).rem_euclid(7),
    }
}

/// One field of the time `t`, NaN when there is none: the year (0), month from 0, day, hour, minute,
/// second, millisecond, or weekday from Sunday (7).
#[inline]
pub fn field(t: f64, which: u8) -> f64 {
    if !t.is_finite() { return f64::NAN; }
    let ms = t as i64;
    let number = match which {
        0 | 1 | 2 => {
            let (year, month, day) = civil_from_days(ms.div_euclid(DAY));
            match which { 0 => year, 1 => i64::from(month) - 1, _ => i64::from(day) }
        }
        _ => within_day(ms, which),
    };
    number as f64
}

/// [`field`] by a number, NaN for one that names none.
#[inline]
pub fn numbered_field(t: f64, which: f64) -> f64 {
    if (0.0..8.0).contains(&which) { field(t, which as u8) } else { f64::NAN }
}

/// The time that has these fields: year, month from 0, day, hour, minute, second, millisecond. What
/// is too much for one carries into the next, and fractions are dropped. NaN when one is not finite
/// or the year is far from any time that exists. Not [`clip`]ped yet.
pub fn from_fields(fields: [f64; 7]) -> f64 {
    let [y, mo, d, h, mi, s, ms] = fields.map(libm::trunc);
    if !y.is_finite() || !mo.is_finite() || !d.is_finite() { return f64::NAN; }
    let year = y + libm::floor(mo / 12.0);
    if libm::fabs(y) > 1e6 || libm::fabs(mo) > 1e7 || libm::fabs(year) > 300_000.0 { return f64::NAN; }
    let month = libm::fmod(mo, 12.0) as i64;
    let month = if month < 0 { month + 12 } else { month };
    let day = days_from_civil(year as i64, month + 1, 1) as f64 + (d - 1.0);
    let time = h * HOUR as f64 + mi * 60_000.0 + s * 1000.0 + ms;
    let t = day * DAY as f64 + time;
    if t.is_finite() { t } else { f64::NAN }
}

/// `t` in whole milliseconds, or NaN when no time is that far from the epoch.
#[inline]
pub fn clip(t: f64) -> f64 {
    if t.abs() <= FARTHEST { libm::trunc(t) + 0.0 } else { f64::NAN }
}

/// The year that a year given in at most two digits stands for: one of the twentieth century.
#[inline]
pub fn full_year(y: f64) -> f64 {
    let year = libm::trunc(y);
    if (0.0..=99.0).contains(&year) { 1900.0 + year } else { y }
}

/// Appends `parts`, each a number padded to a width and the text after it.
fn push(out: &mut String, parts: &[(i64, usize, &str)]) {
    for &(number, width, after) in parts {
        push_padded(out, number, width);
        out.push_str(after);
    }
}

/// `2024-02-29T10:00:00.000Z`, with a sign and six digits for a year that four digits cannot tell.
pub fn iso_text(t: f64) -> Option<String> {
    if !t.is_finite() { return None; }
    let f = Fields::of(t);
    let mut out = String::with_capacity(27);
    let wide = !(0..=9999).contains(&f.year);
    if f.year > 9999 { out.push('+'); }
    push(&mut out, &[(f.year, if wide { 6 } else { 4 }, "-"), (f.month + 1, 2, "-"), (f.day, 2, "T"),
        (f.hour, 2, ":"), (f.minute, 2, ":"), (f.second, 2, "."), (f.milli, 3, "Z")]);
    Some(out)
}

/// `Thu Feb 29 2024`.
pub fn date_text(t: f64) -> Option<String> {
    if !t.is_finite() { return None; }
    let f = Fields::of(t);
    let mut out = String::with_capacity(40);
    out.push_str(WEEKDAYS[f.weekday as usize]);
    out.push(' ');
    out.push_str(MONTHS[f.month as usize]);
    out.push(' ');
    push(&mut out, &[(f.day, 2, " "), (f.year, 4, "")]);
    Some(out)
}

/// `10:00:00 GMT+0100 (zone)`, where the clock is `offset` milliseconds ahead of the universal time.
pub fn clock_text(t: f64, offset: f64, zone: &str) -> Option<String> {
    if !t.is_finite() { return None; }
    let f = Fields::of(t + offset);
    let minutes = (offset / 60_000.0) as i64;
    let mut out = String::with_capacity(28 + zone.len());
    push(&mut out, &[(f.hour, 2, ":"), (f.minute, 2, ":"), (f.second, 2, " GMT")]);
    out.push(if minutes < 0 { '-' } else { '+' });
    push(&mut out, &[(minutes.abs() / 60, 2, ""), (minutes.abs() % 60, 2, " (")]);
    out.push_str(zone);
    out.push(')');
    Some(out)
}

/// `Thu, 29 Feb 2024 10:00:00 GMT`.
pub fn universal_text(t: f64) -> Option<String> {
    if !t.is_finite() { return None; }
    let f = Fields::of(t);
    let mut out = String::with_capacity(29);
    out.push_str(WEEKDAYS[f.weekday as usize]);
    out.push_str(", ");
    push(&mut out, &[(f.day, 2, " ")]);
    out.push_str(MONTHS[f.month as usize]);
    out.push(' ');
    push(&mut out, &[(f.year, 4, " "), (f.hour, 2, ":"), (f.minute, 2, ":"), (f.second, 2, " GMT")]);
    Some(out)
}

/// The time that `text` tells, or NaN: a form of ISO 8601 (`YYYY[-MM[-DD]][THH:mm[:ss[.sss]][Z|±hh:mm]]`,
/// with a sign and six digits for other years), or loosely a date with a clock and a zone in the
/// orders people write them. `to_utc` converts a time on the local clock: that of a text without a
/// zone, except for an ISO date alone, which is universal.
pub fn parse(text: &str, to_utc: &dyn Fn(f64) -> f64) -> f64 {
    let mut read = Reading { scan: Scan { text, at: 0 }, ..Reading::default() };
    let done = match read.iso() {
        Iso::Whole => true,
        Iso::Bad => false,
        Iso::Other(token) => read.loose(token).is_some(),
    };
    if done { read.time(to_utc).unwrap_or(f64::NAN) } else { f64::NAN }
}

#[derive(Clone, Copy, PartialEq)]
enum Token<'a> {
    End,
    /// A number and how many digits it has.
    Number(i64, usize),
    Word(&'a str),
    Space,
    Symbol(u8),
}

#[derive(Clone, Copy, Default)]
struct Scan<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Scan<'a> {
    /// What the characters from here on that pass `test` are.
    fn take(&mut self, test: impl Fn(char) -> bool) -> &'a str {
        let rest = &self.text[self.at..];
        let len = rest.find(|c| !test(c)).unwrap_or(rest.len());
        self.at += len;
        &rest[..len]
    }

    fn next(&mut self) -> Token<'a> {
        let Some(c) = self.text[self.at..].chars().next() else { return Token::End };
        if c.is_ascii_digit() {
            let digits = self.take(|c| c.is_ascii_digit());
            let least = digits.trim_start_matches('0');
            // No year has more digits than these.
            return Token::Number(least[..least.len().min(9)].parse().unwrap_or(0), digits.len());
        }
        let space = |c: char| c.is_whitespace() || c == '\u{FEFF}';
        if c >= 'A' && !space(c) { return Token::Word(self.take(|c| c >= 'A' && !space(c))); }
        self.at += c.len_utf8();
        if space(c) { Token::Space } else { Token::Symbol(if c.is_ascii() { c as u8 } else { 0 }) }
    }

    fn peek(&self) -> Token<'a> { self.clone().next() }

    fn skip(&mut self, symbol: u8) -> bool {
        let found = self.peek() == Token::Symbol(symbol);
        if found { self.next(); }
        found
    }

    /// The next number, when it has `digits` digits and is one of `range`.
    fn exact(&mut self, digits: usize, range: core::ops::RangeInclusive<i64>) -> Option<i64> {
        match self.peek() {
            Token::Number(n, count) if count == digits && range.contains(&n) => { self.next(); Some(n) }
            _ => None,
        }
    }

    /// The digits after a point, as milliseconds.
    fn fraction(&mut self) -> Option<i64> {
        let digits = self.take(|c| c.is_ascii_digit());
        (!digits.is_empty()).then(|| (0..3).fold(0, |n, at| n * 10 + digits.as_bytes().get(at).map_or(0, |d| i64::from(d - b'0'))))
    }
}

/// The hours ahead of universal time of the zones that a loose text can name.
const ZONES: [(&str, i64); 12] = [
    ("Z", 0), ("UT", 0), ("UTC", 0), ("GMT", 0), ("EDT", -4), ("EST", -5), ("CDT", -5), ("CST", -6), ("MDT", -6), ("MST", -7), ("PDT", -7), ("PST", -8),
];

/// How the reading of an ISO form ended: with the text, with an error, or at a token that shows the
/// text to have another form.
enum Iso<'a> { Whole, Bad, Other(Token<'a>) }

#[derive(Default)]
struct Reading<'a> {
    scan: Scan<'a>,
    iso: bool,
    /// The numbers of the date in the order of the text, and how many there are.
    date: [i64; 3],
    dates: usize,
    month: Option<i64>,
    clock: [i64; 4],
    clocks: usize,
    /// The hours that the half of the day adds.
    half: Option<i64>,
    /// The sign, hours and minutes of the zone.
    ahead: Option<i64>,
    hours: Option<i64>,
    minutes: Option<i64>,
}

impl<'a> Reading<'a> {
    fn add_date(&mut self, n: i64) -> Option<()> {
        *self.date.get_mut(self.dates)? = n;
        self.dates += 1;
        Some(())
    }

    fn add_clock(&mut self, n: i64) -> Option<()> {
        *self.clock.get_mut(self.clocks)? = n;
        self.clocks += 1;
        Some(())
    }

    /// Whether `n` can be the minute, second or millisecond that the clock lacks.
    fn clock_wants(&self, n: i64) -> bool {
        match self.clocks { 1 | 2 => n < 60, 3 => n < 1000, _ => false }
    }

    fn set_zone(&mut self, ahead: i64, hours: i64, minutes: Option<i64>) {
        (self.ahead, self.hours, self.minutes) = (Some(ahead), Some(hours), minutes);
    }

    fn iso(&mut self) -> Iso<'a> {
        let first = self.scan.peek();
        let year = match first {
            Token::Symbol(sign @ (b'+' | b'-')) => {
                self.scan.next();
                match self.scan.peek() {
                    Token::Number(n, 6) => {
                        self.scan.next();
                        if sign == b'-' && n == 0 { return Iso::Other(first); }
                        if sign == b'-' { -n } else { n }
                    }
                    _ => return Iso::Other(first),
                }
            }
            Token::Number(n, 4) => { self.scan.next(); n }
            _ => return Iso::Other(self.scan.next()),
        };
        self.date = [year, 1, 1];
        self.dates = 1;
        for most in [12, 31] {
            if !self.scan.skip(b'-') { break; }
            let Some(n) = self.scan.exact(2, 1..=most) else { return Iso::Other(self.scan.next()) };
            self.date[self.dates] = n;
            self.dates += 1;
        }
        match self.scan.peek() {
            Token::Word("T" | "t") => {
                self.scan.next();
                if self.iso_clock().is_none() { return Iso::Bad; }
            }
            Token::End => self.set_zone(1, 0, Some(0)),
            _ => return Iso::Other(self.scan.next()),
        }
        self.iso = true;
        Iso::Whole
    }

    fn iso_clock(&mut self) -> Option<()> {
        let hour = self.scan.exact(2, 0..=24)?;
        let most = if hour == 24 { 0 } else { 59 };
        self.add_clock(hour)?;
        if !self.scan.skip(b':') { return None; }
        let minute = self.scan.exact(2, 0..=most)?;
        self.add_clock(minute)?;
        if self.scan.skip(b':') {
            let second = self.scan.exact(2, 0..=most)?;
            self.add_clock(second)?;
            if self.scan.skip(b'.') {
                let milli = self.scan.fraction()?;
                self.add_clock(milli)?;
            }
        }
        match self.scan.next() {
            Token::End => return Some(()),
            Token::Word("Z" | "z") => self.set_zone(1, 0, Some(0)),
            Token::Symbol(sign @ (b'+' | b'-')) => {
                let (hours, minutes) = match self.scan.exact(4, 0..=9999) {
                    Some(both) => (both / 100, both % 100),
                    None => {
                        let hours = self.scan.exact(2, 0..=23)?;
                        if !self.scan.skip(b':') { return None; }
                        (hours, self.scan.exact(2, 0..=59)?)
                    }
                };
                if hours > 23 || minutes > 59 { return None; }
                self.set_zone(if sign == b'-' { -1 } else { 1 }, hours, Some(minutes));
            }
            _ => return None,
        }
        (self.scan.next() == Token::End).then_some(())
    }

    /// Reads on from `token` by what each number and word looks like. Words that mean nothing are
    /// skipped until the first number, and so is all that stands in parentheses.
    fn loose(&mut self, mut token: Token<'a>) -> Option<()> {
        let mut started = self.dates > 0;
        loop {
            match token {
                Token::End => return Some(()),
                Token::Number(n, _) => {
                    started = true;
                    self.loose_number(n)?;
                }
                Token::Word(word) => {
                    let is = |name: &str| name.eq_ignore_ascii_case(word);
                    let month = word.get(..3).and_then(|short| MONTHS.iter().position(|m| m.eq_ignore_ascii_case(short)));
                    if self.clocks > 0 && (is("am") || is("pm")) {
                        self.half = Some(if is("am") { 0 } else { 12 });
                    } else if let Some(month) = month {
                        self.month = Some(month as i64 + 1);
                        self.scan.skip(b'-');
                    } else if let Some(&(_, hours)) = ZONES.iter().find(|(name, _)| started && is(name)) {
                        self.set_zone(if hours < 0 { -1 } else { 1 }, hours.abs(), Some(0));
                    } else if started || matches!(self.scan.peek(), Token::Number(..)) {
                        return None;
                    }
                }
                Token::Symbol(sign @ (b'+' | b'-')) if self.clocks > 0 || (self.hours, self.minutes) == (Some(0), Some(0)) => {
                    started = true;
                    let (n, digits) = match self.scan.peek() {
                        Token::Number(n, digits) => { self.scan.next(); (n, digits) }
                        _ => (0, 0),
                    };
                    let (hours, minutes) = match digits {
                        _ if self.scan.peek() == Token::Symbol(b':') => (n, None),
                        1 | 2 => (n, Some(0)),
                        3 | 4 => (n / 100, Some(n % 100)),
                        _ => return None,
                    };
                    self.set_zone(if sign == b'-' { -1 } else { 1 }, hours, minutes);
                }
                // A year before the first, as [`date_text`] writes it.
                Token::Symbol(b'-') if self.dates == 1 && self.month.is_some() && matches!(self.scan.peek(), Token::Number(_, 4..)) => {
                    let Token::Number(year, _) = self.scan.next() else { return None };
                    self.add_date(-year)?;
                }
                Token::Symbol(b'+' | b'-' | b')') if started => return None,
                Token::Symbol(b'(') => {
                    let mut depth = 1;
                    while depth > 0 {
                        match self.scan.next() {
                            Token::End => break,
                            Token::Symbol(b'(') => depth += 1,
                            Token::Symbol(b')') => depth -= 1,
                            _ => {}
                        }
                    }
                }
                Token::Symbol(_) | Token::Space => {}
            }
            token = self.scan.next();
        }
    }

    fn loose_number(&mut self, n: i64) -> Option<()> {
        if self.scan.skip(b':') {
            if self.scan.skip(b':') {
                if self.clocks > 0 { return None; }
                self.add_clock(n)?;
                return self.add_clock(0);
            }
            self.add_clock(n)?;
            self.scan.skip(b'.');
        } else if self.scan.skip(b'.') && self.clock_wants(n) {
            self.add_clock(n)?;
            let milli = self.scan.fraction()?;
            // A fraction ends the clock, also where a second is missing or a fourth number was read.
            if self.clocks < self.clock.len() { self.add_clock(milli)?; }
            self.clocks = self.clock.len();
        } else if self.hours.is_some() && self.minutes.is_none() && n < 60 {
            self.minutes = Some(n);
        } else if self.clock_wants(n) {
            self.add_clock(n)?;
            self.clocks = self.clock.len();
            return match self.scan.peek() {
                Token::End | Token::Space | Token::Symbol(b'+' | b'-') | Token::Word("Z" | "z") => Some(()),
                _ => None,
            };
        } else {
            self.add_date(n)?;
            self.scan.skip(b'-');
        }
        Some(())
    }

    fn time(&self, to_utc: &dyn Fn(f64) -> f64) -> Option<f64> {
        if self.dates == 0 { return None; }
        let mut date = self.date;
        date[self.dates..].fill(1);
        let [first, second, third] = date;
        let is_day = |n: i64| (1..=31).contains(&n);
        let (mut year, month, day) = match self.month {
            None if self.iso || !is_day(first) => (first, second, third),
            None => (third, first, second),
            Some(month) if is_day(first) => (second, month, first),
            Some(month) => (first, month, second),
        };
        if !self.iso {
            year += match year { 0..=49 => 2000, 50..=99 => 1900, _ => 0 };
        }
        let [mut hour, minute, second, milli] = self.clock;
        if let Some(half) = self.half {
            if hour > 12 { return None; }
            hour = hour % 12 + half;
        }
        let whole = hour == 24 && (minute, second, milli) == (0, 0, 0);
        if !(1..=12).contains(&month) || !is_day(day) || hour > 23 && !whole || minute > 59 || second > 59 || milli > 999 { return None; }
        let t = from_fields([year, month - 1, day, hour, minute, second, milli].map(|n| n as f64));
        Some(clip(match self.ahead {
            Some(sign) => t - (sign * (self.hours.unwrap_or(0) * 60 + self.minutes.unwrap_or(0))) as f64 * 60_000.0,
            None => to_utc(t),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR_EAST: fn(f64) -> f64 = |t| t - 3_600_000.0;

    #[test]
    fn fields_and_times_convert_both_ways() {
        for t in [0.0, -1.0, 951_782_399_999.0, -62_198_755_200_000.0, FARTHEST, -FARTHEST, 1_709_193_600_123.0] {
            let f = Fields::of(t);
            assert_eq!(from_fields(f.numbers()), t);
            let one_by_one = [0, 1, 2, 3, 4, 5, 6, 7].map(|which| field(t, which) as i64);
            assert_eq!([-1.0, 8.0, f64::NAN].map(|which| numbered_field(t, which).is_nan()), [true; 3]);
            assert_eq!(numbered_field(t, 7.0), field(t, 7));
            assert_eq!(one_by_one, [f.year, f.month, f.day, f.hour, f.minute, f.second, f.milli, f.weekday]);
        }
        assert_eq!(from_fields([2023.0, 14.0, 0.0, 24.0, -1.0, 0.0, 0.5]), from_fields([2024.0, 1.0, 29.0, 23.0, 59.0, 0.0, 0.0]));
        assert_eq!(from_fields([2024.0, -1.0, 1.0, 0.0, 0.0, 0.0, 0.0]), from_fields([2023.0, 11.0, 1.0, 0.0, 0.0, 0.0, 0.0]));
        // Fields too far away to be exact are no time, also where they would meet somewhere near.
        for (year, month) in [(-1e20, 12e20), (2024.0, 1e300), (2024.0, -1e19), (1.1e6, 0.0), (0.0, 1.1e7)] {
            assert!(from_fields([year, month, 1.0, 0.0, 0.0, 0.0, 0.0]).is_nan());
        }
        assert!(from_fields([f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]).is_nan() && field(f64::NAN, 3).is_nan());
        assert!(clip(FARTHEST + 1.0).is_nan() && clip(-0.5).is_sign_positive() && clip(1.9) == 1.0);
        assert_eq!([full_year(99.9), full_year(100.0), full_year(-1.0)], [1999.0, 100.0, -1.0]);
    }

    #[test]
    fn times_have_texts_that_read_back() {
        let t = 1_709_193_600_123.0;
        assert_eq!(iso_text(t).unwrap(), "2024-02-29T08:00:00.123Z");
        assert_eq!(iso_text(-62_198_755_200_000.0).unwrap(), "-000001-01-01T00:00:00.000Z");
        assert_eq!(iso_text(253_402_300_800_000.0).unwrap(), "+010000-01-01T00:00:00.000Z");
        assert_eq!(date_text(t).unwrap(), "Thu Feb 29 2024");
        assert_eq!(clock_text(t, -12_600_000.0, "Newfoundland").unwrap(), "04:30:00 GMT-0330 (Newfoundland)");
        assert_eq!(universal_text(t).unwrap(), "Thu, 29 Feb 2024 08:00:00 GMT");
        assert_eq!(iso_text(f64::NAN), None);
        for t in [t, 0.0, -62_198_755_200_000.0, 253_402_300_800_000.0] {
            assert_eq!(parse(&iso_text(t).unwrap(), &|t| t), t);
            let seconds = libm::floor(t / 1000.0) * 1000.0;
            assert_eq!(parse(&universal_text(t).unwrap(), &|t| t), seconds);
            let text = date_text(t).unwrap() + " " + &clock_text(t, 0.0, "a (nested) zone").unwrap();
            assert_eq!(parse(&text, &|t| t), seconds, "{text}");
        }
    }

    #[test]
    fn loose_texts_are_read_in_the_order_people_write_them() {
        let day = from_fields([2024.0, 0.0, 5.0, 0.0, 0.0, 0.0, 0.0]);
        let local = HOUR_EAST(day);
        for text in ["2024/1/5", "1/5/2024", "2024-1-5", "Jan 5, 2024", "5 January 2024", "5-Jan-2024", "Friday, Jan 5 24", "2024 Jan 5"] {
            assert_eq!(parse(text, &HOUR_EAST), local, "{text}");
        }
        assert_eq!(parse("2024-01-05", &HOUR_EAST), day, "a date alone is universal");
        assert_eq!(parse("2024-01-05T00:00", &HOUR_EAST), local);
        for text in ["Jan 5 2024 12:30 AM", "Jan 5 2024 00:30:00.0", "2024-01-05 00:30"] {
            assert_eq!(parse(text, &HOUR_EAST), local + 1_800_000.0, "{text}");
        }
        for text in ["2024-01-05T10:00:00+02:00", "Jan 5 2024 10:00 GMT+0200", "Fri, 05 Jan 2024 08:00:00 GMT", "Jan 5 2024 3:00 AM EST", "Jan 5 2024 10:00:00 +02:00"] {
            assert_eq!(parse(text, &HOUR_EAST), day + 8.0 * 3_600_000.0, "{text}");
        }
        assert_eq!(parse("2024-01-05 ", &HOUR_EAST), local, "only the exact form is universal");
        for (text, fields) in [("0", [2000, 1, 1, 0, 0]), ("32", [2032, 1, 1, 0, 0]), ("foo 2024", [2024, 1, 1, 0, 0]), ("2024-1", [2024, 1, 1, 0, 0]),
            ("2024-02-29t10:30z", [2024, 2, 29, 10, 30]), ("2024-02-29T10:30+0000", [2024, 2, 29, 10, 30]), ("Jan 1 2024 10:", [2024, 1, 1, 10, 0]), ("2/3/2024 0:30 PM", [2024, 2, 3, 12, 30])] {
            let [y, mo, d, h, mi] = fields.map(f64::from);
            assert_eq!(parse(text, &|t| t), from_fields([y, mo - 1.0, d, h, mi, 0.0, 0.0]), "{text}");
        }
        assert_eq!(parse("Jan 5", &|t| t), from_fields([2001.0, 0.0, 5.0, 0.0, 0.0, 0.0, 0.0]));
        assert_eq!(parse("1 Jan 50", &|t| t), from_fields([1950.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]));
        for text in ["", "x", "2024-13-01", "Jan 5 2024 nonsense", "Jan 5 2024 13:00 PM", "Jan 5 2024 25:00", "1 2 3 4", "Jan 32 2024", "2024-01-05T1:00", "2024-01-05T10", "2024-01-05T10:00+24:00", "99999999999999999999", "Jan 5 2024 5:30pm", "Jan 5 2024 )"] {
            assert!(parse(text, &|t| t).is_nan(), "{text}");
        }
    }
}
