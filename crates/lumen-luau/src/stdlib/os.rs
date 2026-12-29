//! The os library (`loslib.cpp`): `clock`, `date`, `difftime`, `time`, over the shared calendar
//! (`lumen_common::civil`), `strftime` (`lumen_common::strftime`) and local time
//! (`lumen_os::time`).

use crate::bind::TableArg;
use crate::error::{LResult, LuauError};
use crate::obj::{new_table, table};
use crate::runtime::LuauCtx;
use crate::table::Table;
use crate::value::Value;
use lumen_common::civil::Tm;
use lumen_common::strftime::{strftime, ZoneFields};

/// The conversions `os.date` accepts (`LUA_STRFTIMEOPTIONS`).
const OPTIONS: &[u8] = b"aAbBcdHIjmMpSUwWxXyYzZ%";
/// Those of Lua 5.2, which has all of C99, and the ones that may follow its `E` and `O`.
const LUA_OPTIONS: &[u8] = b"aAbBcCdDeFgGhHIjmMnprRStTuUVwWxXyYzZ%";
const LUA_E_OPTIONS: &[u8] = b"cCxXyY";
const LUA_O_OPTIONS: &[u8] = b"deHImMSuUVwWy";

/// Going from a time to a date or back takes about as long as so many calls.
const DATE: usize = 30;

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

fn field(t: &Table, key: &str, default: Option<i64>, lua: bool) -> LResult<i64> {
    match crate::ops::to_number_in(&t.get_str(key.as_bytes()), lua) {
        Some(n) => Ok((n as i64).clamp(-i64::from(i32::MAX), i64::from(i32::MAX))),
        None => default.ok_or_else(|| LuauError::rt(format!("field '{key}' missing in date table"))),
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
    pub fn time(rt: &mut LuauCtx, t: Option<TableArg>) -> LResult<Value> {
        let Some(t) = t else { return Ok(Value::Num(now())) };
        crate::work::calls(DATE);
        let tb = table(&t.0);
        let sec = field(&tb, "sec", Some(0), rt.lua)?;
        let min = field(&tb, "min", Some(0), rt.lua)?;
        let hour = field(&tb, "hour", Some(12), rt.lua)?;
        let day = field(&tb, "day", None, rt.lua)?;
        let month = field(&tb, "month", None, rt.lua)? - 1;
        let year = field(&tb, "year", None, rt.lua)?;
        if rt.lua {
            // `mktime` of C: local time, and also before 1970.
            let isdst = match tb.get_str(b"isdst") {
                Value::Nil => -1,
                v => i32::from(v.truthy()),
            };
            let [mon, mday, hour, min, sec] = [month + 1, day, hour, min, sec].map(|n| n as i32);
            let tm = Tm { year, mon, mday, hour, min, sec, isdst, ..Tm::default() };
            return Ok(lumen_os::time::mktime(&tm).map_or(Value::Nil, |t| Value::Num(t as f64)));
        }
        Ok(timegm(year, month, day, hour, min, sec).map_or(Value::Nil, Value::Num))
    }

    #[op(coerce)]
    pub fn difftime(a: f64, #[default(0.0)] b: f64) -> f64 {
        a.trunc() - b.trunc()
    }

    #[op(coerce)]
    pub fn date(rt: &mut LuauCtx, fmt: Option<&[u8]>, t: Option<f64>) -> LResult<Value> {
        let fmt = fmt.unwrap_or(b"%c");
        crate::work::calls(DATE + fmt.len() * 4);
        let t = t.map_or_else(now, f64::trunc) as i64;
        let (utc, mut s) = match fmt.strip_prefix(b"!") {
            Some(rest) => (true, rest),
            None => (false, fmt),
        };
        let tm = if utc {
            Tm::from_epoch(t, 0)
        } else if t < 0 && !rt.lua {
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
            if c != b'%' || (rest.is_empty() && !rt.lua) {
                out.push(c);
                s = rest;
                continue;
            }
            // The modifiers ask for the locale's other forms, which the `C` locale has none of.
            let (conversion, after) = match rest {
                [b'E', c, after @ ..] if rt.lua && LUA_E_OPTIONS.contains(c) => (*c, after),
                [b'O', c, after @ ..] if rt.lua && LUA_O_OPTIONS.contains(c) => (*c, after),
                [c, after @ ..] if if rt.lua { LUA_OPTIONS } else { OPTIONS }.contains(c) => (*c, after),
                _ => return Err(LuauError::rt("invalid argument #1 to 'date' (invalid conversion specifier)")),
            };
            let spec = format!("%{}", conversion as char);
            out.extend_from_slice(strftime(&spec, &tm, &zone).as_bytes());
            s = after;
        }
        Ok(Value::str(out))
    }
}
