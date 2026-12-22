//! The os library (`loslib.cpp`): `clock`, `date`, `difftime`, `time`, over the shared calendar
//! (`lumen_common::civil`), `strftime` (`lumen_common::strftime`) and local time
//! (`lumen_os::time`).

use crate::bind::TableArg;
use crate::error::{LResult, LuauError};
use crate::obj::{new_table, table};
use crate::table::Table;
use crate::value::Value;
use lumen_common::civil::Tm;
use lumen_common::strftime::{strftime, ZoneFields};

/// The conversions `os.date` accepts (`LUA_STRFTIMEOPTIONS`).
const OPTIONS: &[u8] = b"aAbBcdHIjmMpSUwWxXyYzZ%";

fn now() -> f64 {
    lumen_os::time::SystemTime::now()
        .duration_since(lumen_os::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs() as f64)
}

/// `os_timegm`: the fields as UTC, `None` before 1970 (as upstream).
fn timegm(year: i64, mon0: i64, mday: i64, hour: i64, min: i64, sec: i64) -> Option<f64> {
    let tm = Tm {
        year,
        mon: mon0 as i32 + 1,
        mday: mday as i32,
        ..Tm::default()
    };
    let day = tm.to_epoch_utc().div_euclid(86_400);
    if day < 0 {
        return None;
    }
    let t = day * 86_400 + hour * 3600 + min * 60 + sec;
    (t >= 0).then_some(t as f64)
}

fn field(t: &Table, key: &str, default: Option<i64>) -> LResult<i64> {
    match t.get_str(key.as_bytes()) {
        Value::Num(n) => Ok(n as i64),
        Value::Str(s) => match crate::number::str_to_number(s.as_bytes()) {
            Some(n) => Ok(n as i64),
            None => default.ok_or_else(|| LuauError::rt(format!("field '{key}' missing in date table"))),
        },
        _ => default.ok_or_else(|| LuauError::rt(format!("field '{key}' missing in date table"))),
    }
}

#[lumen_bind::module(name = "os")]
pub mod os {
    use super::*;

    #[op(coerce)]
    pub fn clock() -> f64 {
        static START: std::sync::OnceLock<lumen_os::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(lumen_os::time::Instant::now).elapsed().as_secs_f64()
    }

    #[op(coerce)]
    pub fn time(t: Option<TableArg>) -> LResult<Value> {
        let Some(t) = t else { return Ok(Value::Num(now())) };
        let tb = table(&t.0);
        let sec = field(&tb, "sec", Some(0))?;
        let min = field(&tb, "min", Some(0))?;
        let hour = field(&tb, "hour", Some(12))?;
        let day = field(&tb, "day", None)?;
        let month = field(&tb, "month", None)? - 1;
        let year = field(&tb, "year", None)?;
        Ok(timegm(year, month, day, hour, min, sec).map_or(Value::Nil, Value::Num))
    }

    #[op(coerce)]
    pub fn difftime(a: f64, #[default(0.0)] b: f64) -> f64 {
        a.trunc() - b.trunc()
    }

    #[op(coerce)]
    pub fn date(fmt: Option<&[u8]>, t: Option<f64>) -> LResult<Value> {
        let fmt = fmt.unwrap_or(b"%c");
        let t = t.map_or_else(now, f64::trunc) as i64;
        let (utc, mut s) = match fmt.strip_prefix(b"!") {
            Some(rest) => (true, rest),
            None => (false, fmt),
        };
        let tm = if utc {
            Tm::from_epoch(t, 0)
        } else if t < 0 {
            return Ok(Value::Nil);
        } else {
            match lumen_os::time::localtime(t) {
                Ok(tm) => tm,
                Err(_) => return Ok(Value::Nil),
            }
        };
        if s == b"*t" {
            let mut r = Table::new();
            for (k, v) in [
                ("sec", tm.sec as i64),
                ("min", tm.min as i64),
                ("hour", tm.hour as i64),
                ("day", tm.mday as i64),
                ("month", tm.mon as i64),
                ("year", tm.year),
                ("wday", (tm.wday as i64 + 1) % 7 + 1),
                ("yday", tm.yday as i64),
            ] {
                r.set_str(k, Value::Num(v as f64));
            }
            if tm.isdst >= 0 {
                r.set_str("isdst", Value::Bool(tm.isdst > 0));
            }
            return Ok(new_table(r));
        }
        let zone = ZoneFields {
            name: tm.zone.clone().unwrap_or_else(|| if utc { "UTC".into() } else { String::new() }),
            offset: Some(tm.gmtoff),
            epoch: t,
        };
        let mut out = Vec::new();
        while let Some((&c, rest)) = s.split_first() {
            if c != b'%' || rest.is_empty() {
                out.push(c);
                s = rest;
                continue;
            }
            if !OPTIONS.contains(&rest[0]) {
                return Err(LuauError::rt("invalid argument #1 to 'date' (invalid conversion specifier)"));
            }
            let spec = format!("%{}", rest[0] as char);
            out.extend_from_slice(strftime(&spec, &tm, &zone).as_bytes());
            s = &rest[1..];
        }
        Ok(Value::str(out))
    }
}
