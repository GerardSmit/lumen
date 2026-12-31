//! `Date`: the points in time are [`lumen_common::time_value`]'s, on the engine's local clock.

use super::*;

pub(super) fn now_ms() -> f64 {
    if let Some(ms) = crate::host_now_ms() {
        return ms.trunc();
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

use lumen_common::time_value::{self, clip as time_clip, Fields};
use crate::local_tz::{local_to_utc, offset_ms};

const INVALID: &str = "Invalid Date";

/// The time on the local clock, or `t` itself.
fn on_clock(t: f64, local: bool) -> f64 {
    if local && t.is_finite() { t + offset_ms(t) } else { t }
}

/// The time that `t` on the local clock is, or `t` itself.
fn from_clock(t: f64, local: bool) -> f64 {
    time_clip(if local { local_to_utc(t) } else { t })
}

fn date_str_part(t: f64) -> Option<String> {
    time_value::date_text(on_clock(t, true))
}

fn time_str_part(t: f64) -> Option<String> {
    t.is_finite().then(|| time_value::clock_text(t, offset_ms(t), &crate::local_tz::long_name(t)))?
}

fn date_ms(i: &mut Interp, this: &Value) -> Result<f64, Value> {
    // thisTimeValue: the receiver must be a Date (carry the internal time slot), else TypeError.
    let ms = this.as_obj().and_then(|o| o.borrow().date_value());
    ms.ok_or_else(|| i.make_error("TypeError", "this is not a Date object."))
}

fn store_date_value(object: &crate::value::Gc, milliseconds: f64) {
    object.borrow_mut().set_date_value(milliseconds);
}

fn date_get(i: &mut Interp, this: &Value, sel: u8, local: bool) -> Result<Value, Value> {
    let t = date_ms(i, this)?;
    Ok(Value::Num(time_value::field(on_clock(t, local), sel)))
}

/// The getter of the field `SEL` ([`date_get`]) of local time, or of universal time.
pub(super) fn nf_date_get<const SEL: u8, const LOCAL: bool>(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    date_get(i, &this, SEL, LOCAL)
}

pub(super) fn nf_date_get_time(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    Ok(Value::Num(date_ms(i, &this)?))
}

pub(super) fn nf_date_get_timezone_offset(i: &mut Interp, this: Value, _: &[Value]) -> Result<Value, Value> {
    let t = date_ms(i, &this)?;
    Ok(Value::Num(if t.is_nan() {
        f64::NAN
    } else {
        // Whole minutes, like V8 (an LMT offset's seconds are dropped).
        (-crate::local_tz::offset_ms(t) / 60_000.0).trunc() + 0.0
    }))
}

/// A Date setter that takes the field `first` ([`Fields::numbers`]) and up to `most - 1` that follow
/// it. All arguments are converted, in order, before any field changes. Setting the year of an
/// invalid date starts from the epoch; everything else leaves such a date as the conversions of the
/// arguments left it.
fn date_set_multi(i: &mut Interp, this: &Value, first: usize, args: &[Value], most: usize, local: bool) -> Result<Value, Value> {
    let t = date_ms(i, this)?;
    let mut given = Vec::with_capacity(most);
    for k in 0..args.len().clamp(1, most) {
        given.push(ab(i.to_number(&arg(args, k)))?);
    }
    if t.is_nan() && first != 0 {
        return Ok(Value::Num(f64::NAN));
    }
    let mut fields = Fields::of(if t.is_nan() { 0.0 } else { on_clock(t, local) }).numbers();
    fields[first..first + given.len()].copy_from_slice(&given);
    let ms = from_clock(time_value::from_fields(fields), local);
    if let Value::Obj(o) = this {
        store_date_value(o, ms);
    }
    Ok(Value::Num(ms))
}

fn parse(text: &str) -> f64 {
    time_value::parse(text, &local_to_utc)
}

pub(super) fn date_to_string(t: f64) -> String {
    match (date_str_part(t), time_str_part(t)) {
        (Some(d), Some(tm)) => format!("{d} {tm}"),
        _ => INVALID.to_string(),
    }
}

fn date_ctor(i: &mut Interp, _t: Value, args: &[Value]) -> Result<Value, Value> {
    // Called as a function (no `new`), Date ignores its arguments and returns the
    // current time as a string.
    if !matches!(i.new_target, Value::Obj(_)) {
        return Ok(Value::from_string(date_to_string(now_ms())));
    }
    let ms = match (plain_time(args), args) {
        (Some(ms), _) => ms,
        (None, [v]) => {
            let prim = ab(i.to_primitive(v, crate::eval::Hint::Default))?;
            match prim {
                Value::Str(s) => parse(&s),
                p => time_clip(ab(i.to_number(&p))?),
            }
        }
        (None, _) => {
            from_clock(given_fields(i, args)?, true)
        }
    };
    let obj = new_from_ctor(i, "Date")?;
    obj.borrow_mut()
        .set_exotic(Exotic::Date, Some(Value::Num(ms)));
    Ok(Value::Obj(obj))
}

/// The time `new Date(...args)` stands for, when reading `args` runs no code.
fn plain_time(args: &[Value]) -> Option<f64> {
    match args {
        [] => Some(now_ms()),
        [Value::Num(n)] => Some(time_clip(*n)),
        [Value::Str(s)] => Some(parse(s)),
        // A Date gives its time value directly (no valueOf call).
        [Value::Obj(o)] => o.borrow().date_value(),
        _ => None,
    }
}

/// See [`super::quick::construct`].
#[cfg(feature = "jit")]
pub(super) const MAKERS: [super::quick::Maker; 1] = [(date_ctor, |_, proto, args| {
    let ms = plain_time(args)?;
    let obj = Object::new(Some(proto));
    obj.borrow_mut().set_exotic(Exotic::Date, Some(Value::Num(ms)));
    Some(Value::Obj(obj))
})];

/// The time of the fields `args`, a year and what follows it.
fn given_fields(i: &mut Interp, args: &[Value]) -> Result<f64, Value> {
    let mut fields = [f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0];
    for (field, given) in fields.iter_mut().zip(args) {
        *field = ab(i.to_number(given))?;
    }
    fields[0] = time_value::full_year(fields[0]);
    Ok(time_value::from_fields(fields))
}

#[lumen_bind::module(name = "Date")]
mod utc_static {
    use super::*;

    #[op(name = "UTC", pure, hint(js(builtin, length = "7")))]
    pub fn utc(i: &mut Interp, #[varargs] fields: &[Value]) -> Result<f64, Value> {
        if fields.iter().take(7).any(|v| matches!(v, Value::Obj(_))) {
            i.needs_frame()?;
        }
        Ok(time_clip(given_fields(i, fields)?))
    }
}

pub(super) fn install_date(it: &mut Interp) {
    let proto = Object::new(Some(it.object_proto.clone()));
    it.extra_protos.insert("Date", proto.clone());

    it.def_method(&proto, "getTime", 0, nf_date_get_time);
    it.def_method(&proto, "valueOf", 0, nf_date_get_time);
    it.def_method(&proto, "setTime", 1, |i, this, a| {
        date_ms(i, &this)?; // thisTimeValue brand check
        let v = time_clip(ab(i.to_number(&arg(a, 0)))?);
        if let Value::Obj(o) = &this {
            store_date_value(o, v);
        }
        Ok(Value::Num(v))
    });
    it.def_method(&proto, "getTimezoneOffset", 0, nf_date_get_timezone_offset);
    it.def_method(&proto, "toTemporalInstant", 0, |i, this, _| {
        // RequireInternalSlot([[DateValue]]) then a Temporal.Instant at ms×10^6 ns.
        let ms = date_ms(i, &this)?;
        crate::temporal::instant_from_epoch_ms(i, ms)
    });
    let getters: [(&str, NativeFn, NativeFn); 8] = [
        ("FullYear", nf_date_get::<0, true>, nf_date_get::<0, false>),
        ("Month", nf_date_get::<1, true>, nf_date_get::<1, false>),
        ("Date", nf_date_get::<2, true>, nf_date_get::<2, false>),
        ("Hours", nf_date_get::<3, true>, nf_date_get::<3, false>),
        ("Minutes", nf_date_get::<4, true>, nf_date_get::<4, false>),
        ("Seconds", nf_date_get::<5, true>, nf_date_get::<5, false>),
        ("Milliseconds", nf_date_get::<6, true>, nf_date_get::<6, false>),
        ("Day", nf_date_get::<7, true>, nf_date_get::<7, false>),
    ];
    for (field, local, universal) in getters {
        it.def_method(&proto, &format!("get{field}"), 0, local);
        it.def_method(&proto, &format!("getUTC{field}"), 0, universal);
    }
    it.def_method(&proto, "setFullYear", 3, |i, this, a| {
        date_set_multi(i, &this, 0, a, 3, true)
    });
    // Annex B legacy getYear/setYear (years offset from 1900).
    it.def_method(&proto, "getYear", 0, |i, this, _| {
        let f = ab(i.get_member(&this, "getFullYear"))?;
        let yv = ab(i.call(f, this.clone(), &[]))?;
        let y = ab(i.to_number(&yv))?;
        Ok(Value::Num(if y.is_nan() { f64::NAN } else { y - 1900.0 }))
    });
    it.def_method(&proto, "setYear", 1, |i, this, a| {
        let y = ab(i.to_number(&arg(a, 0)))?;
        let full = time_value::full_year(y);
        date_set_multi(i, &this, 0, &[Value::Num(full)], 1, true)?;
        // TimeClip: setYear reports the stored (possibly NaN) time value.
        date_ms(i, &this).map(Value::Num)
    });
    it.def_method(&proto, "setMonth", 2, |i, this, a| {
        date_set_multi(i, &this, 1, a, 2, true)
    });
    it.def_method(&proto, "setDate", 1, |i, this, a| {
        date_set_multi(i, &this, 2, a, 1, true)
    });
    it.def_method(&proto, "setHours", 4, |i, this, a| {
        date_set_multi(i, &this, 3, a, 4, true)
    });
    it.def_method(&proto, "setMinutes", 3, |i, this, a| {
        date_set_multi(i, &this, 4, a, 3, true)
    });
    it.def_method(&proto, "setSeconds", 2, |i, this, a| {
        date_set_multi(i, &this, 5, a, 2, true)
    });
    it.def_method(&proto, "setMilliseconds", 1, |i, this, a| {
        date_set_multi(i, &this, 6, a, 1, true)
    });
    it.def_method(&proto, "setUTCFullYear", 3, |i, this, a| {
        date_set_multi(i, &this, 0, a, 3, false)
    });
    it.def_method(&proto, "setUTCMonth", 2, |i, this, a| {
        date_set_multi(i, &this, 1, a, 2, false)
    });
    it.def_method(&proto, "setUTCDate", 1, |i, this, a| {
        date_set_multi(i, &this, 2, a, 1, false)
    });
    it.def_method(&proto, "setUTCHours", 4, |i, this, a| {
        date_set_multi(i, &this, 3, a, 4, false)
    });
    it.def_method(&proto, "setUTCMinutes", 3, |i, this, a| {
        date_set_multi(i, &this, 4, a, 3, false)
    });
    it.def_method(&proto, "setUTCSeconds", 2, |i, this, a| {
        date_set_multi(i, &this, 5, a, 2, false)
    });
    it.def_method(&proto, "setUTCMilliseconds", 1, |i, this, a| {
        date_set_multi(i, &this, 6, a, 1, false)
    });
    it.def_method(&proto, "toISOString", 0, |i, this, _| {
        let t = date_ms(i, &this)?;
        let text = time_value::iso_text(t).ok_or_else(|| i.make_error("RangeError", "Invalid time value"))?;
        Ok(Value::from_string(text))
    });
    it.def_method(&proto, "toJSON", 1, |i, this, _| {
        // Generic: ToObject, ToPrimitive(number); a non-finite time is null; else Invoke toISOString.
        let o = to_object_arg(i, this.clone(), "Date.prototype.toJSON")?;
        let ov = Value::Obj(o);
        let tv = ab(i.to_primitive(&ov, crate::eval::Hint::Number))?;
        if let Value::Num(n) = &tv {
            if !n.is_finite() {
                return Ok(Value::Null);
            }
        }
        let iso = ab(i.get_member(&ov, "toISOString"))?;
        if !iso.is_callable() {
            return Err(i.make_error("TypeError", "toISOString is not callable"));
        }
        ab(i.call(iso, ov, &[]))
    });
    it.def_method(&proto, "toString", 0, |i, this, _| {
        let t = date_ms(i, &this)?;
        Ok(Value::from_string(date_to_string(t)))
    });
    it.def_method(&proto, "toDateString", 0, |i, this, _| {
        let t = date_ms(i, &this)?;
        Ok(Value::from_string(
            date_str_part(t).unwrap_or_else(|| INVALID.to_string()),
        ))
    });
    it.def_method(&proto, "toTimeString", 0, |i, this, _| {
        let t = date_ms(i, &this)?;
        Ok(Value::from_string(
            time_str_part(t).unwrap_or_else(|| INVALID.to_string()),
        ))
    });
    it.def_method(&proto, "toUTCString", 0, |i, this, _| {
        let t = date_ms(i, &this)?;
        Ok(Value::from_string(
            time_value::universal_text(t).unwrap_or_else(|| INVALID.to_string()),
        ))
    });
    // toGMTString IS toUTCString (the very same function object).
    let utc = proto.borrow().props.get("toUTCString").map(|p| p.clone());
    if let Some(p) = utc {
        proto.borrow_mut().props.insert("toGMTString", p);
    }
    // toLocale* route through Intl.DateTimeFormat (which exists now).
    it.def_method(&proto, "toLocaleString", 0, |i, this, args| {
        let t = date_ms(i, &this)?;
        if !t.is_finite() {
            return Ok(Value::str(INVALID));
        }
        // ToDateTimeOptions(options, "any", "all"): default to date AND time unless the caller
        // already requested a date or time component (or a dateStyle/timeStyle).
        let opts = date_all_default(i, &arg(args, 1))?;
        intl_delegate(
            i,
            "DateTimeFormat",
            arg(args, 0),
            opts,
            "format",
            &[Value::Num(t)],
        )
    });
    it.def_method(&proto, "toLocaleDateString", 0, |i, this, args| {
        let t = date_ms(i, &this)?;
        if !t.is_finite() {
            return Ok(Value::str(INVALID));
        }
        let opts = date_style_default(i, &arg(args, 1), true)?;
        intl_delegate(
            i,
            "DateTimeFormat",
            arg(args, 0),
            opts,
            "format",
            &[Value::Num(t)],
        )
    });
    it.def_method(&proto, "toLocaleTimeString", 0, |i, this, args| {
        let t = date_ms(i, &this)?;
        if !t.is_finite() {
            return Ok(Value::str(INVALID));
        }
        let opts = date_style_default(i, &arg(args, 1), false)?;
        intl_delegate(
            i,
            "DateTimeFormat",
            arg(args, 0),
            opts,
            "format",
            &[Value::Num(t)],
        )
    });

    let ctor = it.make_native("Date", 7, date_ctor);
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(proto.clone()), false, false, false),
    );
    proto
        .borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    it.def_method(&ctor, "now", 0, nf_date_now);
    it.def_method(&ctor, "parse", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        Ok(Value::Num(parse(&s)))
    });
    it.install_builtins::<utc_static::Module>(&ctor);
    // Date.prototype[@@toPrimitive]: "number" hint uses valueOf, "string"/"default" use toString.
    let prim = it.make_native("[Symbol.toPrimitive]", 1, date_to_primitive);
    if let Some(key) = well_known_key(it, "toPrimitive") {
        // @@toPrimitive is non-writable (unlike ordinary builtin methods).
        proto
            .borrow_mut()
            .props
            .insert(key, Property::data(Value::Obj(prim), false, false, true));
    }
    set_builtin(&it.global, "Date", Value::Obj(ctor));
}

/// Whether `f` is what converts dates.
pub(crate) fn converts_dates(f: &Gc) -> bool {
    super::native_of(f).is_some_and(|f| super::is_native(f, date_to_primitive))
}

/// The time of the date `o`, when that is what its conversion to a number gives and runs no code.
pub(crate) fn counts_as(i: &Interp, o: &Gc) -> Option<f64> {
    let time = o.try_borrow().ok()?.date_value()?;
    let own = |v: Value, is: fn(&Gc) -> bool| v.as_obj().is_some_and(is);
    let usual = own(i.conversion(o)??, converts_dates)
        && own(i.found_text(o, "valueOf")??, |f| super::native_of(f).is_some_and(|f| super::is_native(f, nf_date_get_time)));
    usual.then_some(time)
}

fn date_to_primitive(i: &mut Interp, this: Value, a: &[Value]) -> Result<Value, Value> {
        if !matches!(this, Value::Obj(_)) {
            return Err(i.make_error(
                "TypeError",
                "Date.prototype[Symbol.toPrimitive] on non-object",
            ));
        }
        // The hint must be a primitive String; OrdinaryToPrimitive then tries the two methods in
        // order, returning the first non-object result.
        let hint = match arg(a, 0) {
            Value::Str(s) => s.to_string(),
            other => {
                // Naming a wrong hint may not run the program's own conversions.
                let shown = match &other {
                    Value::Obj(_) => "[object Object]".to_string(),
                    Value::Sym(s) => s.shown(),
                    _ => ab(i.to_string(&other))?.to_string(),
                };
                return Err(i.make_error("TypeError", &format!("Invalid hint: {shown}")));
            }
        };
        let methods: &[&str] = match hint.as_str() {
            "number" => &["valueOf", "toString"],
            "string" | "default" => &["toString", "valueOf"],
            other => return Err(i.make_error("TypeError", &format!("Invalid hint: {other}"))),
        };
        for m in methods {
            let f = ab(i.get_member(&this, m))?;
            if f.is_callable() {
                let r = ab(i.call(f, this.clone(), &[]))?;
                if !matches!(r, Value::Obj(_)) {
                    return Ok(r);
                }
            }
        }
        Err(i.make_error("TypeError", "cannot convert Date to a primitive value"))
}

pub(super) fn nf_date_now(_i: &mut Interp, _t: Value, _a: &[Value]) -> Result<Value, Value> {
    Ok(Value::Num(now_ms()))
}
