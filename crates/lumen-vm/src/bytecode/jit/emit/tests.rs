use super::*;
use lumen_codegen::interp::{run, BufferEnv};
use lumen_codegen::{verify, Function, MemKind, Signature};

const I64: Type = Type::I64;
const I32: Type = Type::I32;
const F64: Type = Type::F64;

fn exec(
    params: &[Type], results: &[Type], args: &[u64], body: impl FnOnce(&mut FunctionBuilder<'_>, &[Value]),
) -> Vec<u64> {
    let mut f = Function::new("emit", Signature::new(params.to_vec(), results.to_vec()));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let given = b.block_params(entry).to_vec();
    body(&mut b, &given);
    b.finish();
    verify::verify(&f).unwrap_or_else(|e| panic!("{e}\n{f}"));
    run(&f, &mut BufferEnv { mem: vec![0; 64] }, args).unwrap_or_else(|code| panic!("trap {code}\n{f}"))
}

fn bits(v: f64) -> u64 {
    v.to_bits()
}
fn w(v: i32) -> u64 {
    v as u32 as u64
}

/// Runs `op` on two values of one type and returns the result.
fn binary(ty: Type, a: u64, b: u64, op: impl FnOnce(&mut FunctionBuilder<'_>, Value, Value) -> Value) -> u64 {
    exec(&[ty, ty], &[ty], &[a, b], |fb, p| {
        let v = op(fb, p[0], p[1]);
        fb.ret(&[v]);
    })[0]
}

fn flag(ty: Type, a: u64, b: u64, op: impl FnOnce(&mut FunctionBuilder<'_>, Value, Value) -> Value) -> bool {
    exec(&[ty, ty], &[I32], &[a, b], |fb, p| {
        let v = op(fb, p[0], p[1]);
        fb.ret(&[v]);
    })[0] == 1
}

fn unary_flag(ty: Type, a: u64, op: impl FnOnce(&mut FunctionBuilder<'_>, Value) -> Value) -> bool {
    exec(&[ty], &[I32], &[a], |fb, p| {
        let v = op(fb, p[0]);
        fb.ret(&[v]);
    })[0] == 1
}

#[test]
fn comparison_codes_follow_the_operand_type() {
    let ops = [CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge];
    let ints = [(-1i64, 1i64), (1, 1), (i64::MIN, i64::MAX), (5, -5)];
    for (x, y) in ints {
        let want = [x == y, x != y, x < y, x <= y, x > y, x >= y];
        for (op, want) in ops.into_iter().zip(want) {
            assert_eq!(flag(I64, x as u64, y as u64, |fb, a, b| compare(fb, op, a, b)), want, "{x} {op:?} {y}");
        }
    }
    let nan = f64::NAN;
    let floats = [(1.0, 2.0), (2.0, 2.0), (nan, 1.0), (1.0, nan), (nan, nan), (-0.0, 0.0), (f64::INFINITY, 1.0)];
    for (x, y) in floats {
        let want = [x == y, x != y, x < y, x <= y, x > y, x >= y];
        for (op, want) in ops.into_iter().zip(want) {
            assert_eq!(flag(F64, bits(x), bits(y), |fb, a, b| compare(fb, op, a, b)), want, "{x} {op:?} {y}");
        }
    }
}

#[test]
fn operator_tables() {
    assert_eq!(float_op(ArithOp::Add), Some(BinaryOp::Fadd));
    assert_eq!(float_op(ArithOp::Sub), Some(BinaryOp::Fsub));
    assert_eq!(float_op(ArithOp::Mul), Some(BinaryOp::Fmul));
    assert_eq!(float_op(ArithOp::Div), Some(BinaryOp::Fdiv));
    assert_eq!(float_op(ArithOp::IDiv), None);
    assert_eq!(float_op(ArithOp::Mod), None);
    assert_eq!(wrapping_op(ArithOp::Mul), Some(BinaryOp::Imul));
    assert_eq!(wrapping_op(ArithOp::Div), None);
    assert_eq!(checked_op(ArithOp::Sub), Some(CheckedOp::IsubOv));
    assert_eq!(checked_op(ArithOp::Pow), None);
}

#[test]
fn not_and_all() {
    for (a, b) in [(0u64, 0u64), (0, 1), (1, 0), (1, 1)] {
        let got = exec(&[I32, I32], &[I32, I32], &[a, b], |fb, p| {
            let both = all(fb, &[p[0], p[1]]);
            let none = not(fb, p[0]);
            fb.ret(&[both, none]);
        });
        assert_eq!(got, [a & b, 1 - a], "{a} {b}");
    }
    let got = exec(&[I32], &[I32], &[1], |fb, p| {
        let one = all(fb, &[p[0]]);
        fb.ret(&[one]);
    });
    assert_eq!(got, [1]);
}

fn checked_run(ty: Type, op: CheckedOp, a: u64, b: u64) -> (u64, bool) {
    let got = exec(&[ty, ty], &[ty, I32], &[a, b], |fb, p| {
        let (v, ov) = checked(fb, op, p[0], p[1]);
        fb.ret(&[v, ov]);
    });
    (got[0], got[1] == 1)
}

#[test]
fn checked_64_bit_add_and_sub_overflow_at_both_ends() {
    let (min, max) = (i64::MIN, i64::MAX);
    let cases = [
        (CheckedOp::IaddOv, max, 1),
        (CheckedOp::IaddOv, min, -1),
        (CheckedOp::IaddOv, max, 0),
        (CheckedOp::IaddOv, min, 0),
        (CheckedOp::IaddOv, -5, 3),
        (CheckedOp::IsubOv, min, 1),
        (CheckedOp::IsubOv, max, -1),
        (CheckedOp::IsubOv, 0, min),
        (CheckedOp::IsubOv, 0, max),
        (CheckedOp::IsubOv, 7, 9),
    ];
    for (op, x, y) in cases {
        let (wrapped, overflow) = match op {
            CheckedOp::IaddOv => x.overflowing_add(y),
            _ => x.overflowing_sub(y),
        };
        assert_eq!(checked_run(I64, op, x as u64, y as u64), (wrapped as u64, overflow), "{op:?} {x} {y}");
    }
}

#[test]
fn checked_64_bit_product_overflows_unless_both_operands_fit_in_32_bits() {
    let narrow = [0i64, 1, -1, 12345, i32::MAX as i64, i32::MIN as i64];
    for x in narrow {
        for y in narrow {
            let (v, overflow) = checked_run(I64, CheckedOp::ImulOv, x as u64, y as u64);
            assert!(!overflow, "{x} * {y}");
            assert_eq!(v as i64, x * y, "{x} * {y}");
        }
    }
    for wide in [i32::MAX as i64 + 1, i32::MIN as i64 - 1, i64::MAX, i64::MIN, 1 << 40] {
        for other in [0i64, 1, 2] {
            assert!(checked_run(I64, CheckedOp::ImulOv, wide as u64, other as u64).1, "{wide} * {other}");
            assert!(checked_run(I64, CheckedOp::ImulOv, other as u64, wide as u64).1, "{other} * {wide}");
        }
    }
    let (v, overflow) = checked_run(I64, CheckedOp::ImulOv, 3, -4i64 as u64);
    assert_eq!((v as i64, overflow), (-12, false));
}

#[test]
fn checked_32_bit_operations_report_overflow_exactly() {
    let (min, max) = (i32::MIN, i32::MAX);
    let cases = [(max, 1), (min, -1), (max, max), (min, min), (min, 1), (0, min), (3, 4), (-3, 4), (46341, 46341), (46340, 46340)];
    for (x, y) in cases {
        for op in [CheckedOp::IaddOv, CheckedOp::IsubOv, CheckedOp::ImulOv] {
            let (wrapped, overflow) = match op {
                CheckedOp::IaddOv => x.overflowing_add(y),
                CheckedOp::IsubOv => x.overflowing_sub(y),
                CheckedOp::ImulOv => x.overflowing_mul(y),
            };
            assert_eq!(checked_run(I32, op, w(x), w(y)), (w(wrapped), overflow), "{op:?} {x} {y}");
        }
    }
}

#[test]
fn division_is_defined_unless_zero_or_min_by_minus_one() {
    for (x, y) in [(7i64, 2i64), (-7, 2), (i64::MIN, 2), (i64::MIN, 1), (i64::MAX, -1), (0, 5)] {
        assert!(flag(I64, x as u64, y as u64, |fb, a, b| division_defined(fb, a, b, true)), "{x} / {y}");
    }
    for (x, y) in [(7i64, 0i64), (0, 0), (i64::MIN, 0), (i64::MIN, -1)] {
        assert!(!flag(I64, x as u64, y as u64, |fb, a, b| division_defined(fb, a, b, true)), "{x} / {y}");
    }
    // Without the overflow test only a zero divisor is refused.
    assert!(flag(I64, i64::MIN as u64, -1i64 as u64, |fb, a, b| division_defined(fb, a, b, false)));
    assert!(!flag(I64, 1, 0, |fb, a, b| division_defined(fb, a, b, false)));
    assert!(!flag(I32, w(i32::MIN), w(-1), |fb, a, b| division_defined(fb, a, b, true)));
    assert!(flag(I32, w(i32::MIN), w(-1), |fb, a, b| division_defined(fb, a, b, false)));
    assert!(flag(I32, w(i32::MIN), w(2), |fb, a, b| division_defined(fb, a, b, true)));
    assert!(!flag(I32, w(5), w(0), |fb, a, b| division_defined(fb, a, b, true)));
}

#[test]
fn special_divisors_are_zero_and_minus_one() {
    for (y, want) in [(0i64, true), (-1, true), (1, false), (2, false), (-2, false), (i64::MIN, false), (i64::MAX, false)] {
        assert_eq!(unary_flag(I64, y as u64, |fb, v| divisor_is_special(fb, v)), want, "{y}");
    }
    for (y, want) in [(0i32, true), (-1, true), (1, false), (i32::MIN, false), (i32::MAX, false)] {
        assert_eq!(unary_flag(I32, w(y), |fb, v| divisor_is_special(fb, v)), want, "{y}");
    }
}

fn floor_div(x: i64, y: i64) -> i64 {
    let q = x.wrapping_div(y);
    if x.wrapping_rem(y) != 0 && ((x < 0) != (y < 0)) { q - 1 } else { q }
}

fn floor_rem(x: i64, y: i64) -> i64 {
    x.wrapping_sub(floor_div(x, y).wrapping_mul(y))
}

#[test]
fn integer_division_truncates_or_floors() {
    let values = [-9i64, -7, -6, -1, 0, 1, 6, 7, 9, i64::MAX, i64::MIN + 1, i64::MIN];
    for x in values {
        for y in values {
            if y == 0 || (x == i64::MIN && y == -1) {
                continue;
            }
            let run_it = |quotient, round| binary(I64, x as u64, y as u64, |fb, a, b| int_divide(fb, a, b, quotient, round));
            assert_eq!(run_it(true, Round::Trunc) as i64, x / y, "{x} / {y}");
            assert_eq!(run_it(false, Round::Trunc) as i64, x % y, "{x} % {y}");
            assert_eq!(run_it(true, Round::Floor) as i64, floor_div(x, y), "floor {x} / {y}");
            assert_eq!(run_it(false, Round::Floor) as i64, floor_rem(x, y), "floor {x} % {y}");
        }
    }
}

#[test]
fn integer_remainder_of_min_by_minus_one_is_zero() {
    for round in [Round::Trunc, Round::Floor] {
        let r = binary(I64, i64::MIN as u64, -1i64 as u64, |fb, a, b| int_divide(fb, a, b, false, round));
        assert_eq!(r, 0, "{round:?}");
    }
    for round in [Round::Trunc, Round::Floor] {
        let r = binary(I32, w(i32::MIN), w(-1), |fb, a, b| int_divide(fb, a, b, false, round));
        assert_eq!(r, 0, "{round:?}");
    }
}

#[test]
fn integer_division_in_32_bits() {
    for (x, y) in [(-7i32, 2i32), (7, -2), (-7, -2), (7, 2), (i32::MIN, 3), (i32::MAX, -3)] {
        let got = binary(I32, w(x), w(y), |fb, a, b| int_divide(fb, a, b, true, Round::Floor));
        assert_eq!(got as u32 as i32 as i64, floor_div(x as i64, y as i64), "{x} // {y}");
        let got = binary(I32, w(x), w(y), |fb, a, b| int_divide(fb, a, b, false, Round::Floor));
        assert_eq!(got as u32 as i32 as i64, floor_rem(x as i64, y as i64), "{x} % {y}");
        let got = binary(I32, w(x), w(y), |fb, a, b| int_divide(fb, a, b, true, Round::Trunc));
        assert_eq!(got as u32 as i32, x / y, "{x} / {y}");
    }
}

#[test]
fn floored_float_remainder_takes_the_sign_of_the_divisor() {
    for (x, y) in [(5.5f64, 2.0f64), (-5.5, 2.0), (5.5, -2.0), (-5.5, -2.0), (6.0, 3.0), (0.25, 1.0)] {
        let want = x - (x / y).floor() * y;
        let got = f64::from_bits(binary(F64, bits(x), bits(y), |fb, a, b| float_floor_mod(fb, a, b)));
        assert_eq!(got.to_bits(), want.to_bits(), "{x} % {y}");
    }
    let nan = f64::from_bits(binary(F64, bits(1.0), bits(0.0), |fb, a, b| float_floor_mod(fb, a, b)));
    assert!(nan.is_nan());
}

fn whole_remainder(x: f64, y: f64) -> Option<f64> {
    let got = exec(&[F64, F64], &[F64, I32], &[bits(x), bits(y)], |fb, p| {
        let miss = fb.create_block();
        let z = float_rem_whole(fb, p[0], p[1], miss);
        let missed = fb.iconst(I32, 0);
        fb.ret(&[z, missed]);
        fb.switch_to_block(miss);
        let (nothing, missed) = (fb.f64const(0.0), fb.iconst(I32, 1));
        fb.ret(&[nothing, missed]);
    });
    (got[1] == 0).then(|| f64::from_bits(got[0]))
}

#[test]
fn whole_remainder_matches_the_integer_remainder() {
    let exact = BinaryOp::MOST_DIVISOR;
    let cases = [
        (7.0, 3.0), (-7.0, 3.0), (7.0, -3.0), (-7.0, -3.0), (6.0, 3.0), (0.0, 5.0), (exact, 3.0), (-exact, 7.0),
        (exact, exact), (5.0, 1.0), (5.0, exact),
    ];
    for (x, y) in cases {
        let want = (x as i64 % y as i64) as f64;
        let got = whole_remainder(x, y).unwrap_or_else(|| panic!("{x} % {y} missed"));
        assert_eq!(got, want, "{x} % {y}");
    }
}

#[test]
fn whole_remainder_of_zero_keeps_the_sign_of_the_dividend() {
    assert_eq!(whole_remainder(6.0, 3.0).unwrap().to_bits(), 0.0f64.to_bits());
    assert_eq!(whole_remainder(-6.0, 3.0).unwrap().to_bits(), (-0.0f64).to_bits());
    assert_eq!(whole_remainder(-0.0, 3.0).unwrap().to_bits(), (-0.0f64).to_bits());
    assert_eq!(whole_remainder(0.0, -3.0).unwrap().to_bits(), 0.0f64.to_bits());
}

#[test]
fn whole_remainder_widens_signed_sources_before_dividing() {
    for (x, y) in [(i32::MIN, -1), (-27, 4), (29, -7), (0, -3), (i32::MAX, 19)] {
        let got = exec(&[I32, I32], &[F64], &[x as u64, y as u64], |fb, p| {
            let miss = fb.create_block();
            let [x, y] = [p[0], p[1]].map(|v| fb.convert(lumen_codegen::ConvOp::FromSint, F64, v));
            let z = float_rem_whole(fb, x, y, miss);
            fb.ret(&[z]);
            fb.switch_to_block(miss);
            let bad = fb.f64const(f64::NAN);
            fb.ret(&[bad]);
        });
        assert_eq!(got[0], (f64::from(x) % f64::from(y)).to_bits());
    }
}

#[test]
fn whole_remainder_of_a_fraction_is_exact() {
    for (x, y) in [(7.5, 2.0), (-7.5, 2.0), (0.3, 1.0), (1234.5678, 360.0), (BinaryOp::MOST_DIVIDEND - 0.5, 7.0), (5.999999999999999, 3.0), (-0.25, -4.0)] {
        assert_eq!(whole_remainder(x, y), Some(x % y), "{x} % {y}");
    }
}

#[test]
fn whole_remainder_by_a_constant_is_that_of_fmod() {
    const MOST: f64 = BinaryOp::MOST_DIVIDEND;
    let by = |x: f64, k: f64| {
        let got = exec(&[F64], &[F64], &[bits(x)], |fb, p| {
            let miss = fb.create_block();
            let y = fb.f64const(k);
            let z = float_rem_whole(fb, p[0], y, miss);
            fb.ret(&[z]);
            fb.switch_to_block(miss);
            let bad = fb.f64const(f64::NAN);
            fb.ret(&[bad]);
        });
        f64::from_bits(got[0])
    };
    for k in [1.0, 2.0, 3.0, 7.0, -7.0, 10.0, 1000.0, 1024.0, 65537.0, 999_999_937.0, BinaryOp::MOST_DIVISOR - 1.0, BinaryOp::MOST_DIVISOR] {
        let size = f64::abs(k);
        let mut all = vec![0.0, 0.1, 0.5, 1.0, 6.999999999999999, MOST, MOST - 0.25, MOST / 3.0];
        for n in [0.5, 1.0, 1.5, 2.0, 3.0, 5.0, 1e6 + 0.5] {
            all.extend([n * size, (n * size).next_down(), (n * size).next_up()]);
        }
        for x in all.into_iter().filter(|x| *x <= MOST) {
            for x in [x, -x] {
                assert_eq!(by(x, k).to_bits(), (x % k).to_bits(), "{x} % {k}");
            }
        }
        assert!(by(f64::NAN, k).is_nan() && by(f64::INFINITY, k).is_nan());
    }
}

#[test]
fn whole_remainder_gives_up_on_anything_else() {
    let beyond = BinaryOp::MOST_DIVIDEND + 1.0;
    let cases = [
        (7.0, 2.5), (7.0, 0.0), (7.0, -0.0), (f64::NAN, 2.0), (7.0, f64::NAN), (f64::INFINITY, 2.0),
        (7.0, f64::INFINITY), (f64::NEG_INFINITY, 2.0), (beyond, 3.0), (7.0, beyond), (-beyond, 3.0), (1e300, 7.0),
        (i64::MAX as f64, 3.0), (i64::MIN as f64, 3.0),
    ];
    for (x, y) in cases {
        assert_eq!(whole_remainder(x, y), None, "{x} % {y}");
    }
}

#[test]
fn integers_are_exact_as_doubles_up_to_two_to_the_53() {
    let limit = 1i64 << 53;
    for (i, want) in [
        (0, true), (1, true), (-1, true), (limit, true), (-limit, true), (limit + 1, false), (-limit - 1, false),
        (i64::MAX, false), (i64::MIN, false),
    ] {
        assert_eq!(unary_flag(I64, i as u64, |fb, v| exact_range(fb, v)), want, "{i}");
    }
}

#[test]
fn within_covers_both_ends_and_the_whole_range() {
    for (i, lo, hi, want) in [
        (5i64, 5i64, 5i64, true), (4, 5, 5, false), (6, 5, 5, false), (-3, -10, 10, true), (-11, -10, 10, false),
        (11, -10, 10, false), (i64::MIN, i64::MIN, i64::MAX, true), (i64::MAX, i64::MIN, i64::MAX, true),
        (i64::MIN, 0, i64::MAX, false), (0, i64::MIN, -1, false),
    ] {
        assert_eq!(unary_flag(I64, i as u64, |fb, v| within(fb, v, lo, hi)), want, "{i} in {lo}..={hi}");
    }
}

fn integer_of(x: f64, lo: i64, hi: i64) -> Option<i64> {
    let got = exec(&[F64], &[I64, I32], &[bits(x)], |fb, p| {
        let miss = fb.create_block();
        let i = integer_within(fb, p[0], lo, hi, miss);
        let missed = fb.iconst(I32, 0);
        fb.ret(&[i, missed]);
        fb.switch_to_block(miss);
        let (nothing, missed) = (fb.iconst(I64, 0), fb.iconst(I32, 1));
        fb.ret(&[nothing, missed]);
    });
    (got[1] == 0).then_some(got[0] as i64)
}

#[test]
fn a_double_is_an_integer_within_bounds_or_nothing() {
    assert_eq!(integer_of(5.0, 0, 10), Some(5));
    assert_eq!(integer_of(0.0, 0, 10), Some(0));
    assert_eq!(integer_of(-0.0, 0, 10), Some(0));
    assert_eq!(integer_of(10.0, 0, 10), Some(10));
    assert_eq!(integer_of(11.0, 0, 10), None);
    assert_eq!(integer_of(-1.0, 0, 10), None);
    assert_eq!(integer_of(5.5, 0, 10), None);
    assert_eq!(integer_of(f64::NAN, 0, 10), None);
    assert_eq!(integer_of(f64::INFINITY, i64::MIN, i64::MAX), None);
    assert_eq!(integer_of(1e300, i64::MIN, i64::MAX), None);
    assert_eq!(integer_of(9223372036854775808.0, i64::MIN, i64::MAX), None);
    assert_eq!(integer_of(-9223372036854775808.0, i64::MIN, i64::MAX), Some(i64::MIN));
    let limit = (1i64 << 53) as f64;
    assert_eq!(integer_of(limit, -(1 << 53), 1 << 53), Some(1 << 53));
    assert_eq!(integer_of(-limit, -(1 << 53), 1 << 53), Some(-(1 << 53)));
    assert_eq!(integer_of(limit * 2.0, -(1 << 53), 1 << 53), None);
}

#[test]
fn magnitude_test_refuses_nan_and_the_limit() {
    for (v, want) in [(0.0, true), (-0.0, true), (2147483647.0, true), (-2147483647.0, true), (2147483648.0, false),
        (-2147483648.0, false), (f64::NAN, false), (f64::INFINITY, false), (f64::NEG_INFINITY, false)]
    {
        assert_eq!(unary_flag(F64, bits(v), |fb, x| magnitude_below(fb, x, 2147483648.0)), want, "{v}");
    }
}

fn truncated(x: f64, to: Type) -> Option<i64> {
    let got = exec(&[F64], &[to, I32], &[bits(x)], |fb, p| {
        let miss = fb.create_block();
        let i = float_to_int(fb, p[0], to, miss);
        let missed = fb.iconst(I32, 0);
        fb.ret(&[i, missed]);
        fb.switch_to_block(miss);
        let (nothing, missed) = (fb.iconst(to, 0), fb.iconst(I32, 1));
        fb.ret(&[nothing, missed]);
    });
    (got[1] == 0).then(|| if to == I32 { got[0] as u32 as i32 as i64 } else { got[0] as i64 })
}

#[test]
fn doubles_truncate_to_integers_inside_the_range_only() {
    assert_eq!(truncated(2.9, I64), Some(2));
    assert_eq!(truncated(-2.9, I64), Some(-2));
    assert_eq!(truncated(-0.0, I64), Some(0));
    assert_eq!(truncated(3e9, I64), Some(3_000_000_000));
    assert_eq!(truncated(9.3e18, I64), None);
    assert_eq!(truncated(-9.3e18, I64), None);
    assert_eq!(truncated(f64::NAN, I64), None);
    assert_eq!(truncated(f64::INFINITY, I64), None);
    assert_eq!(truncated(2147483647.9, I32), Some(2147483647));
    assert_eq!(truncated(-2147483647.9, I32), Some(-2147483647));
    assert_eq!(truncated(2147483648.0, I32), None);
    assert_eq!(truncated(-2147483648.0, I32), None);
    assert_eq!(truncated(3e9, I32), None);
    assert_eq!(truncated(f64::NAN, I32), None);
}

#[test]
fn integers_are_true_unless_zero() {
    for (v, want) in [(0i64, false), (1, true), (-1, true), (i64::MIN, true), (i64::MAX, true)] {
        assert_eq!(unary_flag(I64, v as u64, |fb, x| int_truth(fb, x)), want, "{v}");
    }
    for (v, want) in [(0i32, false), (1, true), (-1, true), (i32::MIN, true)] {
        assert_eq!(unary_flag(I32, w(v), |fb, x| int_truth(fb, x)), want, "{v}");
    }
}

#[test]
fn floats_are_true_unless_zero_and_by_rule_nan() {
    let cases = [
        (0.0, false, false), (-0.0, false, false), (1.5, true, true), (-1.5, true, true), (f64::NAN, true, false),
        (f64::INFINITY, true, true), (f64::NEG_INFINITY, true, true), (f64::MIN_POSITIVE / 2.0, true, true),
    ];
    for (v, plain, not_nan) in cases {
        assert_eq!(unary_flag(F64, bits(v), |fb, x| float_truth(fb, x, false)), plain, "{v}");
        assert_eq!(unary_flag(F64, bits(v), |fb, x| float_truth(fb, x, true)), not_nan, "{v} without NaN");
    }
    for (v, want) in [(0.0f32, false), (-0.0, false), (2.0, true), (f32::NAN, false)] {
        assert_eq!(unary_flag(Type::F32, v.to_bits() as u64, |fb, x| float_truth(fb, x, true)), want, "{v}f32");
    }
}

fn guarded_shift(op: BinaryOp, ty: Type, value: u64, count: u64) -> Option<u64> {
    let got = exec(&[ty, ty], &[ty, I32], &[value, count], |fb, p| {
        let ok = shift_count_in_range(fb, ty, p[1]);
        let shifted = fb.binary(op, p[0], p[1]);
        fb.ret(&[shifted, ok]);
    });
    (got[1] == 1).then_some(got[0])
}

#[test]
fn shift_counts_must_stay_below_the_width() {
    for count in [0u64, 1, 31, 62, 63] {
        assert_eq!(guarded_shift(BinaryOp::Ishl, I64, 1, count), Some(1u64 << count), "<< {count}");
    }
    for count in [64u64, 65, 127, 128, 1 << 32, u64::MAX, i64::MIN as u64] {
        assert_eq!(guarded_shift(BinaryOp::Ishl, I64, 1, count), None, "<< {count}");
    }
    assert_eq!(guarded_shift(BinaryOp::Sshr, I64, i64::MIN as u64, 63), Some(u64::MAX));
    assert_eq!(guarded_shift(BinaryOp::Ushr, I64, i64::MIN as u64, 63), Some(1));
    for count in [0u64, 1, 31] {
        assert_eq!(guarded_shift(BinaryOp::Ishl, I32, 1, count), Some(1u64 << count), "i32 << {count}");
    }
    for count in [32u64, 33, 64, 0xffff_ffff] {
        assert_eq!(guarded_shift(BinaryOp::Ishl, I32, 1, count), None, "i32 << {count}");
    }
}

#[test]
fn machine_shifts_reduce_the_count_modulo_the_width() {
    let shifted = |op, count: u64| exec(&[I64, I64], &[I64], &[0x8000_0000_0000_0003, count], |fb, p| {
        let v = fb.binary(op, p[0], p[1]);
        fb.ret(&[v]);
    })[0];
    for count in [0u64, 1, 63, 64, 65, 128, 129, u64::MAX] {
        let n = (count & 63) as u32;
        assert_eq!(shifted(BinaryOp::Ishl, count), 0x8000_0000_0000_0003u64.wrapping_shl(n), "<< {count}");
        assert_eq!(shifted(BinaryOp::Ushr, count), 0x8000_0000_0000_0003u64.wrapping_shr(n), ">>> {count}");
        assert_eq!(shifted(BinaryOp::Sshr, count), (0x8000_0000_0000_0003u64 as i64).wrapping_shr(n) as u64, ">> {count}");
    }
}

#[test]
fn loops_count_in_the_direction_of_the_step() {
    for (step, i, limit) in [
        (1i64, 3i64, 3i64), (1, 4, 3), (1, 2, 3), (-1, 3, 3), (-1, 2, 3), (-1, 4, 3), (0, 3, 3), (0, 2, 3), (0, 4, 3),
        (5, i64::MAX, i64::MAX), (-5, i64::MIN, i64::MIN),
    ] {
        let up = step > 0;
        let inclusive = if up { i <= limit } else { i >= limit };
        let exclusive = if up { i < limit } else { i > limit };
        let run_it = |inclusive| exec(&[I64, I64, I64], &[I32], &[step as u64, i as u64, limit as u64], |fb, p| {
            let v = within_limit(fb, p[0], p[1], p[2], inclusive);
            fb.ret(&[v]);
        })[0] == 1;
        assert_eq!(run_it(true), inclusive, "step {step}: {i} <= {limit}");
        assert_eq!(run_it(false), exclusive, "step {step}: {i} < {limit}");
    }
}

#[test]
fn float_loops_stop_on_nan_and_treat_zero_as_down() {
    let nan = f64::NAN;
    for (step, i, limit) in [
        (1.0, 1.0, 3.0), (1.0, 3.0, 3.0), (1.0, 3.5, 3.0), (-1.0, 3.0, 3.0), (-0.5, 2.5, 3.0), (0.0, 3.0, 3.0), (-0.0, 1.0, 3.0),
        (1.0, nan, 3.0), (1.0, 1.0, nan), (nan, 1.0, 3.0), (nan, 4.0, 3.0), (f64::INFINITY, 1.0, f64::INFINITY),
    ] {
        let up = step > 0.0;
        let inclusive = if up { i <= limit } else { i >= limit };
        let exclusive = if up { i < limit } else { i > limit };
        let run_it = |inclusive| exec(&[F64, F64, F64], &[I32], &[bits(step), bits(i), bits(limit)], |fb, p| {
            let v = within_limit(fb, p[0], p[1], p[2], inclusive);
            fb.ret(&[v]);
        })[0] == 1;
        assert_eq!(run_it(true), inclusive, "step {step}: {i} <= {limit}");
        assert_eq!(run_it(false), exclusive, "step {step}: {i} < {limit}");
    }
}

#[test]
fn step_directions() {
    for (step, up, down) in [(1i64, true, false), (-1, false, true), (0, false, false), (i64::MAX, true, false), (i64::MIN, false, true)] {
        assert_eq!(unary_flag(I64, step as u64, |fb, s| counts_up(fb, s)), up, "{step}");
        assert_eq!(unary_flag(I64, step as u64, |fb, s| counts_down(fb, s)), down, "{step}");
    }
    for (step, up, down) in [(1.0, true, false), (-1.0, false, true), (0.0, false, false), (-0.0, false, false), (f64::NAN, false, false)] {
        assert_eq!(unary_flag(F64, bits(step), |fb, s| counts_up(fb, s)), up, "{step}");
        assert_eq!(unary_flag(F64, bits(step), |fb, s| counts_down(fb, s)), down, "{step}");
    }
}

fn address(index: u64, count: u64, stride: i64, pointer: Type) -> Option<u64> {
    let got = exec(&[I64, I64], &[pointer, I32], &[index, count], |fb, p| {
        let miss = fb.create_block();
        let at = element_address(fb, p[0], p[1], stride, miss, |fb| fb.iconst(pointer, 1000));
        let missed = fb.iconst(I32, 0);
        fb.ret(&[at, missed]);
        fb.switch_to_block(miss);
        let (nothing, missed) = (fb.iconst(pointer, 0), fb.iconst(I32, 1));
        fb.ret(&[nothing, missed]);
    });
    (got[1] == 0).then_some(got[0])
}

#[test]
fn an_element_address_needs_an_index_below_the_count() {
    for pointer in [I64, I32] {
        assert_eq!(address(0, 4, 8, pointer), Some(1000));
        assert_eq!(address(3, 4, 8, pointer), Some(1024));
        assert_eq!(address(3, 4, 24, pointer), Some(1072));
        assert_eq!(address(3, 4, 1, pointer), Some(1003));
        assert_eq!(address(4, 4, 8, pointer), None);
        assert_eq!(address(0, 0, 8, pointer), None);
        assert_eq!(address(-1i64 as u64, 4, 8, pointer), None);
        assert_eq!(address(i64::MIN as u64, 4, 8, pointer), None);
        assert_eq!(address(u32::MAX as u64, u32::MAX as u64, 8, pointer), None);
    }
}

#[test]
fn the_element_is_loaded_only_after_the_bounds_test() {
    let got = exec(&[I64, I64], &[I64], &[9, 4], |fb, p| {
        let miss = fb.create_block();
        let at = element_address(fb, p[0], p[1], 8, miss, |fb| fb.load(MemKind::I64, p[0], 1 << 30));
        fb.ret(&[at]);
        fb.switch_to_block(miss);
        let missed = fb.iconst(I64, -1);
        fb.ret(&[missed]);
    });
    assert_eq!(got, [u64::MAX]);
}
