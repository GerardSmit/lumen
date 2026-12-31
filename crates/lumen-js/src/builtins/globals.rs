//! Split out of builtins/mod.rs (behavior-preserving move).

use super::*;

#[lumen_bind::module(name = "globalThis")]
mod annex_b {
    use super::*;

    #[op(pure, hint(js(builtin)))]
    pub fn escape(i: &mut Interp, string: Value) -> Result<Value, Value> {
        if matches!(string, Value::Obj(_)) {
            i.needs_frame()?;
        }
        let s = ab(i.to_string(&string))?;
        let keep = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'@' | b'*' | b'_' | b'+' | b'-' | b'.' | b'/');
        if s.bytes().all(keep) {
            return Ok(Value::Str(s));
        }
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut out = String::with_capacity(s.len() * 3);
        for unit in crate::jstr::units(&s) {
            let c = usize::from(unit);
            let hex = |shift: usize| char::from(HEX[(c >> shift) & 15]);
            match u8::try_from(unit) {
                Ok(byte) if keep(byte) => out.push(char::from(byte)),
                Ok(_) => out.extend(['%', hex(4), hex(0)]),
                Err(_) => out.extend(['%', 'u', hex(12), hex(8), hex(4), hex(0)]),
            }
        }
        Ok(Value::from_string(out))
    }
}

pub(super) fn install_globals(it: &mut Interp) {
    // The test262 async harness ($DONE) reports completion via `print`; route it to the console.
    global_fn(it, "print", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        i.console.push(s.to_string());
        Ok(Value::Undefined)
    });
    global_fn(it, "parseInt", 2, nf_parse_int);
    global_fn(it, "parseFloat", 1, nf_parse_float);
    // Number.parseInt / Number.parseFloat are the same functions as the globals.
    if let Some(num) = it.global.borrow().props.get("Number").map(|p| p.value()) {
        let pi = it.global.borrow().props.get("parseInt").map(|p| p.value());
        let pf = it
            .global
            .borrow()
            .props
            .get("parseFloat")
            .map(|p| p.value());
        if let (Value::Obj(n), Some(pi), Some(pf)) = (num, pi, pf) {
            n.borrow_mut()
                .props
                .insert("parseInt", Property::builtin(pi));
            n.borrow_mut()
                .props
                .insert("parseFloat", Property::builtin(pf));
        }
    }
    global_fn(it, "isNaN", 1, nf_is_nan);
    global_fn(it, "isFinite", 1, nf_is_finite);
    // Annex B escape/unescape.
    it.install_builtins::<annex_b::Module>(&it.global.clone());
    global_fn(it, "unescape", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        let chars: Vec<char> = s.chars().collect();
        let mut units: Vec<u16> = Vec::new();
        let mut k = 0;
        while k < chars.len() {
            if chars[k] == '%' {
                if k + 5 < chars.len() + 1 && chars.get(k + 1) == Some(&'u') {
                    if let Some(h) = chars
                        .get(k + 2..k + 6)
                        .and_then(|s| u16::from_str_radix(&s.iter().collect::<String>(), 16).ok())
                    {
                        units.push(h);
                        k += 6;
                        continue;
                    }
                } else if let Some(h) = chars
                    .get(k + 1..k + 3)
                    .and_then(|s| u16::from_str_radix(&s.iter().collect::<String>(), 16).ok())
                {
                    units.push(h);
                    k += 3;
                    continue;
                }
            }
            units.push(chars[k] as u16);
            k += 1;
        }
        Ok(Value::from_string(crate::jstr::from_units(&units)))
    });
    global_fn(it, "encodeURIComponent", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        uri_encode(&s, "")
            .map(Value::from_string)
            .ok_or_else(|| i.make_error("URIError", "URI malformed"))
    });
    global_fn(it, "encodeURI", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        uri_encode(&s, ";,/?:@&=+$#")
            .map(Value::from_string)
            .ok_or_else(|| i.make_error("URIError", "URI malformed"))
    });
    global_fn(it, "decodeURIComponent", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        uri_decode(&s, "")
            .map(Value::from_string)
            .ok_or_else(|| i.make_error("URIError", "URI malformed"))
    });
    // decodeURI leaves escapes of the reservedSet (and '#') untouched.
    global_fn(it, "decodeURI", 1, |i, _t, a| {
        let s = ab(i.to_string(&arg(a, 0)))?;
        uri_decode(&s, ";/?:@&=+$,#")
            .map(Value::from_string)
            .ok_or_else(|| i.make_error("URIError", "URI malformed"))
    });

    // Indirect eval: runs in the global scope. (A *direct* `eval(...)` call is intercepted in
    // `eval_call` and run in the caller's scope; both share this same function object.)
    let eval_fn = it.make_native("eval", 1, |i, _this, args| {
        if crate::native_ops::dynamic_code_disabled() {
            return Err(i.make_error("EvalError", "dynamic code is not available in an AOT build"));
        }
        crate::bytecode::reflect::native_transparent(i);
        let code = match arg(args, 0) {
            Value::Str(s) => s,
            other => return Ok(other),
        };
        let env = i.global_env.clone();
        ab(i.perform_eval(&code, &env, false))
    });
    set_builtin(&it.global, "eval", Value::Obj(eval_fn.clone()));
    it.eval_fn = Some(eval_fn);
}

pub(super) fn nf_is_finite(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    Ok(Value::Bool(ab(i.to_number(&arg(a, 0)))?.is_finite()))
}

pub(super) fn nf_is_nan(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    Ok(Value::Bool(ab(i.to_number(&arg(a, 0)))?.is_nan()))
}

pub(super) fn nf_parse_float(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    Ok(Value::Num(match a.first() {
        Some(Value::Str(s)) => parse_float(s),
        // Decimal formatting round-trips, except that either zero prints as "0".
        Some(Value::Num(n)) => if *n == 0.0 { 0.0 } else { *n },
        _ => parse_float(&ab(i.to_string(&arg(a, 0)))?),
    }))
}

pub(super) fn nf_parse_int(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    // The text of such a number starts with its integer part.
    if let [Value::Num(n)] | [Value::Num(n), Value::Undefined] = a {
        if *n == 0.0 || (1e-6..1e21).contains(&n.abs()) {
            return Ok(Value::Num(if *n == 0.0 { 0.0 } else { n.trunc() }));
        }
    }
    let converted;
    let s = match a.first() {
        Some(Value::Str(s)) => s,
        _ => {
            converted = ab(i.to_string(&arg(a, 0)))?;
            &converted
        }
    };
    // The radix is ToUint32'd (wrapping), so e.g. 2^32+2 means radix 2 and Infinity means 0.
    let radix = match arg(a, 1) {
        Value::Undefined => 0,
        v => ab(i.to_uint32(&v))?,
    };
    Ok(Value::Num(parse_int(s, radix)))
}

pub(super) fn install_console(it: &mut Interp) {
    let console = it.new_object();
    let log: NativeFn = |i, _t, a| {
        let parts: Result<Vec<String>, Value> = a
            .iter()
            .map(|v| ab(i.to_string(v)).map(|s| s.to_string()))
            .collect();
        i.console.push(parts?.join(" "));
        Ok(Value::Undefined)
    };
    for name in ["log", "info", "warn", "error", "debug"] {
        it.def_method(&console, name, 0, log);
    }
    set_builtin(&it.global, "console", Value::Obj(console));
}

fn parse_int(s: &str, radix: u32) -> f64 {
    lumen_common::float::text::parse_integer(s, radix, true).unwrap_or(f64::NAN)
}

fn parse_float(s: &str) -> f64 {
    lumen_common::float::text::parse_number_prefix(s).unwrap_or(f64::NAN)
}
