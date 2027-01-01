//! Points in time in milliseconds since 1970 over the shared core `lumen_common::time_value`. The
//! clock of a compiled program shows universal time.
use super::*;
use lumen_common::time_value::{self as core, Fields};

#[cfg_attr(not(feature = "aot-specialize"), inline(never))]
#[cfg_attr(feature = "aot-specialize", inline(always))]
pub(super) fn call(ctx: &Context, id: Intrinsic, args: &[Value]) -> Res<Value> {
    if id == Intrinsic::TimeParse {
        let subject = arg(args, 0);
        let Some(text) = ctx.text_of(&subject) else { return ctx.raise(abi::TYPE) };
        return Ok(Value::num(::core::str::from_utf8(text.bytes()).map_or(f64::NAN, |text| core::parse(text, &|t| t))));
    }
    let time = num_arg(ctx, args, 0)?;
    let which = usize::try_from(int_arg(ctx, args, 1)?).unwrap_or(usize::MAX);
    match id {
        Intrinsic::TimeField => Ok(Value::num(core::numbered_field(time, which as f64))),
        Intrinsic::TimeWith => {
            let mut fields = Fields::of(time).numbers();
            let given = snapshot(ctx, &arg(args, 2))?;
            let Some(places) = fields.get_mut(which..).filter(|places| !time.is_nan() && places.len() >= given.len()) else { return Ok(Value::num(f64::NAN)) };
            for (place, value) in places.iter_mut().zip(&given) {
                *place = ctx.to_num(value)?;
            }
            Ok(Value::num(core::clip(core::from_fields(fields))))
        }
        Intrinsic::TimeText => {
            let zone = opt(args, 2).map(|zone| ctx.display(zone, false)).transpose()?;
            let clock = || core::clock_text(time, 0.0, zone.as_deref().unwrap_or("UTC"));
            let text = match which {
                0 => core::iso_text(time),
                1 => core::date_text(time),
                2 => clock(),
                3 => core::date_text(time).zip(clock()).map(|(date, clock)| date + " " + &clock),
                4 => core::universal_text(time),
                _ => return ctx.raise(abi::DOMAIN),
            };
            text.map_or(Ok(Value::NIL), |text| ctx.new_text(&text))
        }
        _ => ctx.raise(abi::DOMAIN),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    #[test]
    fn times_go_to_fields_and_texts_and_back() {
        let rules = Rules::new(crate::aot_abi::ZERO_BASED, crate::aot_abi::UTF16, abi::NumberFormat::Shortest).with(Rules::DOUBLE_NUMBERS);
        with_names(rules, &[], |ctx| {
            let run = |id, args: &[Value]| call(ctx, id, args).unwrap();
            let text = |t: &str| ctx.new_text(t).unwrap();
            let shown = |v: Value| ctx.display(&v, false).unwrap();
            let time = run(Intrinsic::TimeParse, &[text("1969-12-31T23:59:58.250Z")]);
            assert_eq!(time.as_num(), Some(-1750.0));
            let fields: Vec<_> = (0..8).map(|i| run(Intrinsic::TimeField, &[time.clone(), Value::int(i)]).as_num().unwrap()).collect();
            assert_eq!(fields, [1969.0, 11.0, 31.0, 23.0, 59.0, 58.0, 250.0, 3.0]);
            let given = ctx.new_list(abi::LIST, vec![Value::num(1970.0), Value::num(0.0), Value::num(32.0)]).unwrap();
            let moved = run(Intrinsic::TimeWith, &[time.clone(), Value::int(0), given.clone()]);
            assert_eq!(shown(run(Intrinsic::TimeText, &[moved, Value::int(0)])), "1970-02-01T23:59:58.250Z");
            assert_eq!(shown(run(Intrinsic::TimeText, &[time.clone(), Value::int(4)])), "Wed, 31 Dec 1969 23:59:58 GMT");
            // More values than there are fields behind the first, and a time that is none.
            assert!(run(Intrinsic::TimeWith, &[time, Value::int(5), given]).as_num().unwrap().is_nan());
            let none = run(Intrinsic::TimeParse, &[text("no time")]);
            assert!(run(Intrinsic::TimeText, &[none, Value::int(1)]).is_nil());
            assert_eq!(call(ctx, Intrinsic::TimeText, &[Value::num(0.0), Value::int(9)]).unwrap_err(), EXCEPTION);
        });
    }
}
