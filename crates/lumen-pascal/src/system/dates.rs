//! `TDateTime` (a `Double` counting days since 1899-12-30) functions.

use lumen_bind::Var;
use lumen_common::civil::{civil_from_days, days_from_civil, days_in_month, is_leap, iso_weekday};
use lumen_common::local_tz;

use crate::ops::R;
use crate::runtime::PasCtx;
use crate::system::{custom, wr, Formats};

const MS_DAY: i64 = 86_400_000;
/// 1970-01-01 as a `TDateTime`.
const UNIX_DELTA: i64 = 25_569;

/// The whole days and the milliseconds of the day of `dt`. A negative `dt` has its time of day
/// counted forward from midnight of its date, as Delphi does.
fn split(dt: f64) -> (i64, i64) {
    let total = (dt * MS_DAY as f64).round() as i64;
    (total / MS_DAY, (total % MS_DAY).abs())
}

fn total_ms(dt: f64) -> i64 {
    (dt * MS_DAY as f64).round() as i64
}

fn civil(days: i64) -> (i64, i64, i64) {
    let (y, m, d) = civil_from_days(days - UNIX_DELTA);
    (y, m as i64, d as i64)
}

fn clock(ms: i64) -> (i64, i64, i64, i64) {
    (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn encode_date(y: i64, m: i64, d: i64) -> Option<f64> {
    let valid = (1..=9999).contains(&y) && (1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m as u8) as i64;
    valid.then(|| (days_from_civil(y, m, d) + UNIX_DELTA) as f64)
}

fn encode_time(h: i64, n: i64, s: i64, ms: i64) -> Option<f64> {
    let valid = (0..24).contains(&h) && (0..60).contains(&n) && (0..60).contains(&s) && (0..1000).contains(&ms);
    valid.then(|| (h * 3_600_000 + n * 60_000 + s * 1000 + ms) as f64 / MS_DAY as f64)
}

fn compose(date: f64, time: f64) -> f64 {
    if date >= 0.0 {
        date + time
    } else {
        date - time
    }
}

fn bad_date() -> crate::value::Value {
    custom("Invalid argument to date encode".into())
}

fn bad_time() -> crate::value::Value {
    custom("Invalid argument to time encode".into())
}

fn local_now() -> (i64, i64) {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let local = ms + local_tz::offset_ms(ms as f64) as i64;
    (local.div_euclid(MS_DAY) + UNIX_DELTA, local.rem_euclid(MS_DAY))
}

fn current_year() -> i64 {
    civil(local_now().0).0
}

enum Tok {
    Lit(String),
    C,
    D(usize),
    M(usize),
    Y(usize),
    H(usize),
    N(usize),
    S(usize),
    Z(usize),
    T(usize),
    AmPm(String),
    DateSep,
    TimeSep,
}

fn push_lit(out: &mut Vec<Tok>, s: &str) {
    match out.last_mut() {
        Some(Tok::Lit(l)) => l.push_str(s),
        _ => out.push(Tok::Lit(s.to_string())),
    }
}

fn tokenize(fmt: &str) -> Vec<Tok> {
    let c: Vec<char> = fmt.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let lower = ch.to_ascii_lowercase();
        match lower {
            'c' => {
                out.push(Tok::C);
                i += 1;
            }
            'd' | 'm' | 'y' | 'h' | 'n' | 's' | 'z' | 't' => {
                let n = c[i..].iter().take_while(|x| x.to_ascii_lowercase() == lower).count();
                out.push(match lower {
                    'd' => Tok::D(n),
                    'm' => Tok::M(n),
                    'y' => Tok::Y(n),
                    'h' => Tok::H(n),
                    'n' => Tok::N(n),
                    's' => Tok::S(n),
                    'z' => Tok::Z(n),
                    _ => Tok::T(n),
                });
                i += n;
            }
            'a' => {
                let rest: String = c[i..].iter().take(5).collect::<String>().to_ascii_lowercase();
                let len = if rest.starts_with("am/pm") {
                    5
                } else if rest.starts_with("ampm") {
                    4
                } else if rest.starts_with("a/p") {
                    3
                } else {
                    0
                };
                if len > 0 {
                    out.push(Tok::AmPm(c[i..i + len].iter().collect()));
                    i += len;
                } else {
                    push_lit(&mut out, "a");
                    i += 1;
                }
            }
            '/' => {
                out.push(Tok::DateSep);
                i += 1;
            }
            ':' => {
                out.push(Tok::TimeSep);
                i += 1;
            }
            '\'' | '"' => {
                let start = i + 1;
                let mut end = start;
                while end < c.len() && c[end] != ch {
                    end += 1;
                }
                let text: String = c[start..end].iter().collect();
                push_lit(&mut out, &text);
                i = (end + 1).min(c.len());
            }
            _ => {
                push_lit(&mut out, &ch.to_string());
                i += 1;
            }
        }
    }
    out
}

fn num(v: i64, width: usize) -> String {
    format!("{v:0width$}")
}

fn name_of(list: &[String], i: i64) -> &str {
    usize::try_from(i).ok().and_then(|i| list.get(i)).map_or("", String::as_str)
}

fn render(fmt: &str, dt: f64, f: &Formats, depth: u8) -> String {
    if depth > 2 {
        return String::new();
    }
    let (days, ms) = split(dt);
    let (y, mo, d) = civil(days);
    let (h, n, s, z) = clock(ms);
    let weekday = iso_weekday(days - UNIX_DELTA) % 7;
    let toks = tokenize(fmt);
    let ampm = toks.iter().any(|t| matches!(t, Tok::AmPm(_)));
    let mut out = String::new();
    let mut after_h = false;
    for (k, t) in toks.iter().enumerate() {
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::DateSep => out.push(f.date_sep),
            Tok::TimeSep => out.push(f.time_sep),
            _ => {
                let next_is_seconds = toks[k + 1..].iter().find(|t| !matches!(t, Tok::TimeSep)).is_some_and(|t| matches!(t, Tok::S(_)));
                match t {
                    Tok::C => {
                        out.push_str(&render(&f.short_date, dt, f, depth + 1));
                        if ms != 0 {
                            out.push(' ');
                            out.push_str(&render(&f.long_time, dt, f, depth + 1));
                        }
                    }
                    Tok::D(c) => match c {
                        1 | 2 => out.push_str(&num(d, *c)),
                        3 => out.push_str(name_of(&f.short_day_names, weekday)),
                        4 => out.push_str(name_of(&f.day_names, weekday)),
                        5 => out.push_str(&render(&f.short_date, dt, f, depth + 1)),
                        _ => out.push_str(&render(&f.long_date, dt, f, depth + 1)),
                    },
                    Tok::M(c) if after_h || next_is_seconds => out.push_str(&num(n, if *c >= 2 { 2 } else { 0 })),
                    Tok::M(c) => match c {
                        1 | 2 => out.push_str(&num(mo, *c)),
                        3 => out.push_str(name_of(&f.short_month_names, mo - 1)),
                        _ => out.push_str(name_of(&f.month_names, mo - 1)),
                    },
                    Tok::Y(c) => out.push_str(&if *c <= 2 { num(y % 100, 2) } else { num(y, 4) }),
                    Tok::H(c) => {
                        let hour = if ampm { (h + 11) % 12 + 1 } else { h };
                        out.push_str(&num(hour, if *c >= 2 { 2 } else { 0 }));
                    }
                    Tok::N(c) => out.push_str(&num(n, if *c >= 2 { 2 } else { 0 })),
                    Tok::S(c) => out.push_str(&num(s, if *c >= 2 { 2 } else { 0 })),
                    Tok::Z(c) => out.push_str(&num(z, if *c >= 2 { 3 } else { 0 })),
                    Tok::T(c) => out.push_str(&render(if *c == 1 { &f.short_time } else { &f.long_time }, dt, f, depth + 1)),
                    Tok::AmPm(spec) => {
                        let pm = h >= 12;
                        let lower = spec.to_ascii_lowercase();
                        if lower == "ampm" {
                            out.push_str(if pm { &f.pm } else { &f.am });
                        } else {
                            let word = match (lower == "a/p", pm) {
                                (true, true) => "p",
                                (true, false) => "a",
                                (false, true) => "pm",
                                (false, false) => "am",
                            };
                            if spec.starts_with(|c: char| c.is_ascii_uppercase()) {
                                out.push_str(&word.to_ascii_uppercase());
                            } else {
                                out.push_str(word);
                            }
                        }
                    }
                    Tok::Lit(_) | Tok::DateSep | Tok::TimeSep => {}
                }
                after_h = matches!(t, Tok::H(_));
            }
        }
    }
    out
}

/// Delphi's `FormatDateTime`.
fn format_datetime(fmt: &str, dt: f64, f: &Formats) -> String {
    render(fmt, dt, f, 0)
}

fn default_text(dt: f64, f: &Formats) -> String {
    let (days, ms) = split(dt);
    if ms == 0 {
        render(&f.short_date, dt, f, 1)
    } else if days == 0 {
        render(&f.long_time, dt, f, 1)
    } else {
        format!("{} {}", render(&f.short_date, dt, f, 1), render(&f.long_time, dt, f, 1))
    }
}

enum Part {
    Num(i64, usize),
    Name(String),
}

fn parts(s: &str) -> Option<Vec<Part>> {
    let mut out = Vec::new();
    for tok in s.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()) {
        if tok.chars().all(|c| c.is_ascii_digit()) {
            out.push(Part::Num(tok.parse().ok()?, tok.len()));
        } else if tok.chars().all(char::is_alphabetic) {
            out.push(Part::Name(tok.to_string()));
        } else {
            return None;
        }
    }
    Some(out)
}

/// The order of `d`, `m` and `y` in the short date pattern.
fn date_order(f: &Formats) -> Vec<char> {
    let mut order: Vec<char> = Vec::new();
    for c in f.short_date.chars().map(|c| c.to_ascii_lowercase()) {
        if matches!(c, 'd' | 'm' | 'y') && !order.contains(&c) {
            order.push(c);
        }
    }
    for c in ['y', 'm', 'd'] {
        if !order.contains(&c) {
            order.push(c);
        }
    }
    order
}

fn month_named(name: &str, f: &Formats) -> Option<i64> {
    let at = |list: &[String]| list.iter().position(|n| n.eq_ignore_ascii_case(name));
    at(&f.month_names).or_else(|| at(&f.short_month_names)).map(|i| i as i64 + 1)
}

fn expand_year(y: i64, digits: usize, now: i64) -> i64 {
    if digits > 2 {
        return y;
    }
    let mut full = now / 100 * 100 + y;
    if full < now - 50 {
        full += 100;
    } else if full > now + 49 {
        full -= 100;
    }
    full
}

fn parse_date(s: &str, f: &Formats, now_year: i64) -> Option<f64> {
    let mut p = parts(s)?;
    let total = p.len();
    if !(2..=3).contains(&total) {
        return None;
    }
    let mut order = date_order(f);
    let (mut y, mut m, mut d) = (now_year, 0, 0);
    if let Some(at) = p.iter().position(|x| matches!(x, Part::Name(_))) {
        let Part::Name(name) = p.remove(at) else { return None };
        m = month_named(&name, f)?;
        order.retain(|c| *c != 'm');
    }
    if let Some(at) = p.iter().position(|x| matches!(x, Part::Num(_, digits) if *digits >= 3)) {
        let Part::Num(v, _) = p.remove(at) else { return None };
        y = v;
        order.retain(|c| *c != 'y');
        if at == 0 {
            order.sort_by_key(|c| *c == 'd');
        }
    } else if total == 2 {
        order.retain(|c| *c != 'y');
    }
    for (part, slot) in p.into_iter().zip(order) {
        let Part::Num(v, digits) = part else { return None };
        match slot {
            'y' => y = expand_year(v, digits, now_year),
            'm' => m = v,
            _ => d = v,
        }
    }
    encode_date(y, m, d)
}

fn parse_time(s: &str, f: &Formats) -> Option<f64> {
    let mut t = s.trim().to_string();
    let lower = t.to_ascii_lowercase();
    let mut pm = None;
    for (suffix, is_pm) in [(f.pm.to_ascii_lowercase(), true), (f.am.to_ascii_lowercase(), false), ("pm".into(), true), ("am".into(), false)] {
        if !suffix.is_empty() && lower.ends_with(&suffix) {
            t = t.get(..t.len() - suffix.len())?.to_string();
            pm = Some(is_pm);
            break;
        }
    }
    let t = t.trim();
    let (main, frac) = match t.split_once('.').filter(|_| f.time_sep != '.') {
        Some((a, b)) => (a, b),
        None => (t, ""),
    };
    if !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ms: i64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    let nums: Vec<i64> = main
        .split(|c| c == f.time_sep || c == ':')
        .map(|x| {
            let x = x.trim();
            (!x.is_empty() && x.chars().all(|c| c.is_ascii_digit())).then(|| x.parse().ok()).flatten()
        })
        .collect::<Option<_>>()?;
    if !(2..=3).contains(&nums.len()) {
        return None;
    }
    let mut h = nums[0];
    if let Some(pm) = pm {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = h % 12 + if pm { 12 } else { 0 };
    }
    encode_time(h, nums[1], nums.get(2).copied().unwrap_or(0), ms)
}

fn parse_date_time(s: &str, f: &Formats, now_year: i64) -> Option<f64> {
    let t = s.trim();
    if let Some(time) = parse_time(t, f).filter(|_| t.contains(f.time_sep) || t.contains(':')) {
        return Some(time);
    }
    match t.split_once(char::is_whitespace) {
        Some((a, b)) => Some(compose(parse_date(a, f, now_year)?, parse_time(b, f)?)),
        None => parse_date(t, f, now_year),
    }
}

fn shift_months(dt: f64, n: i64) -> R<f64> {
    let (days, ms) = split(dt);
    let (y, m, d) = civil(days);
    let total = y * 12 + (m - 1) + n;
    let (ny, nm) = (total.div_euclid(12), total.rem_euclid(12) + 1);
    let nd = d.min(if (1..=9999).contains(&ny) { days_in_month(ny, nm as u8) as i64 } else { 0 });
    let date = encode_date(ny, nm, nd).ok_or_else(bad_date)?;
    Ok(compose(date, ms as f64 / MS_DAY as f64))
}

fn shift_ms(dt: f64, n: i64) -> f64 {
    total_ms(dt).saturating_add(n) as f64 / MS_DAY as f64
}

fn between(a: f64, b: f64, unit: i64) -> i64 {
    (total_ms(a) - total_ms(b)).abs() / unit
}

#[lumen_bind::module(name = "dateutils")]
pub mod fns {
    use super::*;

    #[op(only(pascal))]
    pub fn encode_date(y: u16, m: u16, d: u16) -> R<f64> {
        super::encode_date(y as i64, m as i64, d as i64).ok_or_else(bad_date)
    }

    #[op(only(pascal))]
    pub fn encode_time(h: u16, n: u16, s: u16, ms: u16) -> R<f64> {
        super::encode_time(h as i64, n as i64, s as i64, ms as i64).ok_or_else(bad_time)
    }

    #[op(only(pascal))]
    pub fn encode_date_time(y: u16, m: u16, d: u16, h: u16, n: u16, s: u16, ms: u16) -> R<f64> {
        let date = super::encode_date(y as i64, m as i64, d as i64).ok_or_else(bad_date)?;
        let time = super::encode_time(h as i64, n as i64, s as i64, ms as i64).ok_or_else(bad_time)?;
        Ok(compose(date, time))
    }

    #[op(only(pascal))]
    pub fn try_encode_date(y: u16, m: u16, d: u16, dt: &mut Var<f64>) -> bool {
        match super::encode_date(y as i64, m as i64, d as i64) {
            Some(v) => {
                wr(dt, v);
                true
            }
            None => false,
        }
    }

    #[op(only(pascal))]
    pub fn try_encode_time(h: u16, n: u16, s: u16, ms: u16, dt: &mut Var<f64>) -> bool {
        match super::encode_time(h as i64, n as i64, s as i64, ms as i64) {
            Some(v) => {
                wr(dt, v);
                true
            }
            None => false,
        }
    }

    #[op(only(pascal))]
    pub fn decode_date(dt: f64, y: &mut Var<u16>, m: &mut Var<u16>, d: &mut Var<u16>) {
        let (yy, mm, dd) = civil(split(dt).0);
        wr(y, yy as u16);
        wr(m, mm as u16);
        wr(d, dd as u16);
    }

    #[op(only(pascal))]
    pub fn decode_time(dt: f64, h: &mut Var<u16>, n: &mut Var<u16>, s: &mut Var<u16>, ms: &mut Var<u16>) {
        let (hh, nn, ss, zz) = clock(split(dt).1);
        wr(h, hh as u16);
        wr(n, nn as u16);
        wr(s, ss as u16);
        wr(ms, zz as u16);
    }

    #[op(only(pascal))]
    pub fn day_of_week(dt: f64) -> i32 {
        (iso_weekday(split(dt).0 - UNIX_DELTA) % 7) as i32 + 1
    }

    #[op(only(pascal))]
    pub fn date() -> f64 {
        local_now().0 as f64
    }

    #[op(only(pascal))]
    pub fn time() -> f64 {
        local_now().1 as f64 / MS_DAY as f64
    }

    #[op(only(pascal))]
    pub fn now() -> f64 {
        let (days, ms) = local_now();
        days as f64 + ms as f64 / MS_DAY as f64
    }

    #[op(only(pascal))]
    pub fn date_time_to_unix(dt: f64) -> i64 {
        ((dt - UNIX_DELTA as f64) * 86_400.0).round() as i64
    }

    #[op(only(pascal))]
    pub fn unix_to_date_time(u: i64) -> f64 {
        u as f64 / 86_400.0 + UNIX_DELTA as f64
    }

    #[op(only(pascal))]
    pub fn date_to_str(cx: &mut PasCtx, dt: f64) -> String {
        render(&cx.formats.short_date, dt, &cx.formats, 1)
    }

    #[op(only(pascal))]
    pub fn time_to_str(cx: &mut PasCtx, dt: f64) -> String {
        render(&cx.formats.long_time, dt, &cx.formats, 1)
    }

    #[op(only(pascal))]
    pub fn date_time_to_str(cx: &mut PasCtx, dt: f64) -> String {
        default_text(dt, &cx.formats)
    }

    #[op(only(pascal))]
    pub fn str_to_date(cx: &mut PasCtx, s: &str) -> R<f64> {
        parse_date(s.trim(), &cx.formats, current_year()).ok_or_else(|| custom(format!("'{s}' is not a valid date")))
    }

    #[op(only(pascal))]
    pub fn str_to_time(cx: &mut PasCtx, s: &str) -> R<f64> {
        parse_time(s, &cx.formats).ok_or_else(|| custom(format!("'{s}' is not a valid time")))
    }

    #[op(only(pascal))]
    pub fn str_to_date_time(cx: &mut PasCtx, s: &str) -> R<f64> {
        parse_date_time(s, &cx.formats, current_year()).ok_or_else(|| custom(format!("'{s}' is not a valid date and time")))
    }

    #[op(only(pascal))]
    pub fn format_date_time(cx: &mut PasCtx, fmt: &str, dt: f64) -> String {
        format_datetime(fmt, dt, &cx.formats)
    }

    #[op(only(pascal))]
    pub fn inc_day(dt: f64, n: Option<i64>) -> f64 {
        dt + n.unwrap_or(1) as f64
    }

    #[op(only(pascal))]
    pub fn inc_hour(dt: f64, n: Option<i64>) -> f64 {
        shift_ms(dt, n.unwrap_or(1).saturating_mul(3_600_000))
    }

    #[op(only(pascal))]
    pub fn inc_minute(dt: f64, n: Option<i64>) -> f64 {
        shift_ms(dt, n.unwrap_or(1).saturating_mul(60_000))
    }

    #[op(only(pascal))]
    pub fn inc_second(dt: f64, n: Option<i64>) -> f64 {
        shift_ms(dt, n.unwrap_or(1).saturating_mul(1000))
    }

    #[op(only(pascal))]
    pub fn inc_milli_second(dt: f64, n: Option<i64>) -> f64 {
        shift_ms(dt, n.unwrap_or(1))
    }

    #[op(only(pascal))]
    pub fn inc_month(dt: f64, n: Option<i32>) -> R<f64> {
        shift_months(dt, n.unwrap_or(1) as i64)
    }

    #[op(only(pascal))]
    pub fn days_between(a: f64, b: f64) -> i64 {
        between(a, b, MS_DAY)
    }

    #[op(only(pascal))]
    pub fn hours_between(a: f64, b: f64) -> i64 {
        between(a, b, 3_600_000)
    }

    #[op(only(pascal))]
    pub fn minutes_between(a: f64, b: f64) -> i64 {
        between(a, b, 60_000)
    }

    #[op(only(pascal))]
    pub fn seconds_between(a: f64, b: f64) -> i64 {
        between(a, b, 1000)
    }

    #[op(only(pascal))]
    pub fn day_of(dt: f64) -> u16 {
        civil(split(dt).0).2 as u16
    }

    #[op(only(pascal))]
    pub fn month_of(dt: f64) -> u16 {
        civil(split(dt).0).1 as u16
    }

    #[op(only(pascal))]
    pub fn year_of(dt: f64) -> u16 {
        civil(split(dt).0).0 as u16
    }

    #[op(only(pascal))]
    pub fn hour_of(dt: f64) -> u16 {
        clock(split(dt).1).0 as u16
    }

    #[op(only(pascal))]
    pub fn minute_of(dt: f64) -> u16 {
        clock(split(dt).1).1 as u16
    }

    #[op(only(pascal))]
    pub fn second_of(dt: f64) -> u16 {
        clock(split(dt).1).2 as u16
    }

    #[op(only(pascal))]
    pub fn date_of(dt: f64) -> f64 {
        split(dt).0 as f64
    }

    #[op(only(pascal))]
    pub fn time_of(dt: f64) -> f64 {
        split(dt).1 as f64 / MS_DAY as f64
    }

    #[op(only(pascal))]
    pub fn is_leap_year(year: u16) -> bool {
        is_leap(year as i64)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn dt(y: i64, m: i64, d: i64, h: i64, n: i64, s: i64) -> f64 {
        compose(encode_date(y, m, d).unwrap(), encode_time(h, n, s, 0).unwrap())
    }

    #[test]
    fn encoding() {
        assert_eq!(encode_date(1899, 12, 30), Some(0.0));
        assert_eq!(encode_date(1970, 1, 1), Some(25569.0));
        assert_eq!(encode_date(2023, 2, 29), None);
        assert_eq!(encode_date(1899, 12, 29), Some(-1.0));
        assert!(encode_time(24, 0, 0, 0).is_none());
        assert_eq!(encode_time(12, 0, 0, 0), Some(0.5));
    }

    #[test]
    fn splitting() {
        assert_eq!(split(0.75), (0, 64_800_000));
        assert_eq!(split(-1.25), (-1, 21_600_000));
        assert_eq!(civil(split(25569.5).0), (1970, 1, 1));
    }

    #[test]
    fn formatting() {
        let f = Formats::default();
        let t = dt(2024, 3, 9, 15, 4, 5);
        assert_eq!(format_datetime("yyyy-mm-dd hh:nn:ss", t, &f), "2024-03-09 15:04:05");
        assert_eq!(format_datetime("d/m/yy", t, &f), "9-3-24");
        assert_eq!(format_datetime("dddd d mmmm yyyy", t, &f), "Saturday 9 March 2024");
        assert_eq!(format_datetime("ddd mmm", t, &f), "Sat Mar");
        assert_eq!(format_datetime("h:nn am/pm", t, &f), "3:04 pm");
        assert_eq!(format_datetime("hh:mm:ss", t, &f), "15:04:05");
        assert_eq!(format_datetime("hh:mm AM/PM", t, &f), "03:04 PM");
        assert_eq!(format_datetime("'at' hh", t, &f), "at 15");
        assert_eq!(format_datetime("c", t, &f), "2024-03-09 15:04:05");
        assert_eq!(format_datetime("zzz", t, &f), "000");
        assert_eq!(default_text(t.floor(), &f), "2024-03-09");
    }

    #[test]
    fn parsing() {
        let f = Formats::default();
        assert_eq!(parse_date("2024-03-09", &f, 2024), encode_date(2024, 3, 9));
        assert_eq!(parse_date("9 Mar 2024", &f, 2024), encode_date(2024, 3, 9));
        assert_eq!(parse_date("2024-02-30", &f, 2024), None);
        assert_eq!(parse_time("15:04:05", &f), encode_time(15, 4, 5, 0));
        assert_eq!(parse_time("3:04 PM", &f), encode_time(15, 4, 0, 0));
        assert_eq!(parse_time("12:00:00.5", &f), encode_time(12, 0, 0, 500));
        assert_eq!(parse_date_time("2024-03-09 15:04", &f, 2024), Some(dt(2024, 3, 9, 15, 4, 0)));
        assert_eq!(parse_time("25:00", &f), None);
    }

    #[test]
    fn arithmetic() {
        let t = dt(2024, 1, 31, 10, 0, 0);
        assert_eq!(shift_months(t, 1).unwrap(), dt(2024, 2, 29, 10, 0, 0));
        assert_eq!(shift_months(t, -2).unwrap(), dt(2023, 11, 30, 10, 0, 0));
        assert_eq!(between(t, t + 2.5, MS_DAY), 2);
        assert!((shift_ms(t, 3_600_000) - dt(2024, 1, 31, 11, 0, 0)).abs() < 1e-9);
    }
}
