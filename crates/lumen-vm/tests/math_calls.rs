//! Math functions (`Lang::math_call`), called without the native call protocol by the interpreter,
//! and in place by native code, and natives with an entry on words (`Lang::raw_entry`), which native
//! code calls: with the results of the ordinary call.

mod support;

use std::rc::Rc;

use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::bytecode::*;

/// The same checks on the language with floats only and the one with integers of its own.
macro_rules! suite {
    ($toy:ident, $($case:ident)*) => {
        mod $toy {
            use super::support::$toy::*;
            use super::*;

            fn toy(mode: JitMode) -> Toy {
                Toy {
                    jit: ToyJit(mode),
                    ..Toy::default()
                }
            }

            /// `f(g, n, x, y)`: call `g` with the first `argc` of `x` and `y`, `n` times; the last result.
            fn repeat(argc: u8) -> Value {
                repeat_of(2, argc)
            }

            /// [`repeat`] with `max` arguments to call `g` with.
            fn repeat_of(max: u8, argc: u8) -> Value {
                let mut b = Builder::<Toy>::new("repeat", 2 + max, false);
                let (last, count, call) = (2 + max, 3 + max, 6 + max);
                b.abc(Op::LoadNil, last, 0, 0);
                b.abc(Op::Move, count, 1, 0);
                b.load_int(count + 1, 1).unwrap();
                b.load_int(count + 2, 1).unwrap();
                let exit = b.jump(Op::ForNPrep, count);
                let body = b.pc();
                b.abc(Op::Move, call, 0, 0);
                for k in 0..max {
                    b.abc(Op::Move, call + 1 + k, 2 + k, 0);
                }
                b.abc(Op::Call, call, argc + 1, 2);
                b.abc(Op::Move, last, call, 0);
                b.jump_to(Op::ForNLoop, count, None, body).unwrap();
                b.here(exit).unwrap();
                b.abc(Op::Return, last, 2, 0);
                func(build(b))
            }

            fn proto_of(f: &Value) -> Rc<Proto<Toy>> {
                match f {
                    Value::Func(c) => c.proto.clone(),
                    _ => panic!("not a function"),
                }
            }

            /// Warm a call site up on `g(warm)`, then check `cases` (a function, its arguments and
            /// the result as text), interpreted, interpreted then compiled, and compiled at once.
            fn check(g: NativeFn, warm: &[Value], cases: &[(NativeFn, &[Value], &str)]) {
                let args = |g: NativeFn, n: i64, xs: &[Value]| {
                    let mut out = vec![Value::Native(g), Toy::from_int(n)];
                    out.extend_from_slice(xs);
                    out.resize(4, Value::Nil);
                    out
                };
                for mode in [JitMode::Off, JitMode::On, JitMode::Eager] {
                    let f = repeat(warm.len() as u8);
                    let mut vm = toy(mode);
                    run_fn(&mut vm, f.clone(), &args(g, 100_000, warm)).unwrap();
                    assert_eq!(vm.math_calls, 0, "{mode:?}");
                    if mode == JitMode::On {
                        assert!(proto_of(&f).jit.has_code());
                    }
                    for &(g, xs, want) in cases {
                        let got = match run_fn(&mut vm, f.clone(), &args(g, 3, xs)) {
                            Ok(v) => format!("{:?}", v[0]),
                            Err(e) => format!("error {e:?}"),
                        };
                        assert_eq!(got, want, "{xs:?} {mode:?}");
                    }
                }
            }

            /// As [`check`], for natives that have an entry on words. `warm` and the cases are what is
            /// called and its arguments.
            fn check_words(warm: &[Value], cases: &[(&[Value], &str)]) {
                let args = |n: i64, xs: &[Value]| {
                    let mut out = vec![xs[0].clone(), Toy::from_int(n)];
                    out.extend_from_slice(&xs[1..]);
                    out.resize(5, Value::Nil);
                    out
                };
                for mode in [JitMode::Off, JitMode::On, JitMode::Eager] {
                    let f = repeat_of(3, warm.len() as u8 - 1);
                    let mut vm = toy(mode);
                    run_fn(&mut vm, f.clone(), &args(100_000, warm)).unwrap();
                    match mode {
                        JitMode::On => assert!(vm.word_calls < 50_000, "{} ordinary calls", vm.word_calls),
                        JitMode::Off => assert_eq!(vm.word_calls, 100_000),
                        _ => {}
                    }
                    for &(xs, want) in cases {
                        let got = match run_fn(&mut vm, f.clone(), &args(3, xs)) {
                            Ok(v) => format!("{:?}", v[0]),
                            Err(e) => format!("error {e:?}"),
                        };
                        assert_eq!(got, want, "{xs:?} {mode:?}");
                    }
                }
            }

            $($case!();)*
        }
    };
}

macro_rules! words {
    ($own:literal) => {
        /// An integer as text, one of the language's own where it has any.
        fn int(n: i64) -> String {
            format!("{n}{}", if $own { "i" } else { "" })
        }

        #[test]
        fn words_of_every_kind() {
            let (f, t, l) = (Value::Native(n_blend), Value::Bool(true), Value::Bool(false));
            check_words(&[f.clone(), num(2.5), Toy::from_int(3), t.clone()], &[
                (&[f.clone(), num(2.5), Toy::from_int(3), t.clone()], &int(9)),
                (&[f.clone(), num(2.5), Toy::from_int(-3), l.clone()], &int(-6)),
                (&[f.clone(), Toy::from_int(2), Toy::from_int(i32::MIN.into()), l.clone()], &int(2 * i64::from(i32::MIN))),
                (&[f.clone(), num(1.0), Toy::from_int(1 << 31), l.clone()], &format!("error \"argument 1 is Some({})\"", int(1 << 31)).replace("Some(", "").replace(")\"", "\"")),
                (&[f.clone(), num(1.0), num(1.5), l.clone()], "error \"argument 1 is 1.5\""),
                (&[f.clone(), num(1.0), Toy::from_int(1), Value::Nil], "error \"argument 2 is nil\""),
                (&[f.clone(), num(1.0), Toy::from_int(0), l.clone()], "error \"blend of nothing\""),
                (&[f, num(1.0), Toy::from_int(1), l], &int(1)),
            ]);
        }

        #[test]
        fn wide_words() {
            let f = Value::Native(n_pack);
            let i = Toy::from_int;
            let (exact, past) = (i(1 << 21), i(1 << 31));
            let as_own = |n: u64| if $own { int(n as i64) } else { format!("error \"wide {n}\"") };
            check_words(&[f.clone(), i(1), i(2)], &[
                (&[f.clone(), i(1), i(2)], &int((1 << 32) + 2)),
                (&[f.clone(), i((1 << 21) - 1), i(u32::MAX.into())], &int((1 << 53) - 1)),
                (&[f.clone(), exact, i(0)], &as_own(1 << 53)),
                (&[f.clone(), past, i(5)], &format!("error \"wide {}\"", (1u64 << 63) + 5)),
                (&[f.clone(), i(-1), i(5)], &format!("error \"argument 0 is {}\"", int(-1))),
                (&[f, i(0), i(7)], &int(7)),
            ]);
        }

        #[test]
        fn floats_and_booleans_as_results() {
            let (h, w) = (Value::Native(n_half), Value::Native(n_whole));
            check_words(&[h.clone(), num(3.0)], &[
                (&[h.clone(), num(-0.0)], "-0"),
                (&[h.clone(), num(f64::NAN)], "NaN"),
                (&[h.clone(), num(0.1)], &format!("{}", f64::from(0.1f32 / 2.0))),
                (&[h.clone(), Toy::from_int(5)], "2.5"),
                // Others at the same site.
                (&[w.clone(), Toy::from_int(5)], "false"),
                (&[Value::Native(n_floor), num(5.5)], "5"),
                (&[h, num(8.0)], "4"),
            ]);
            check_words(&[w.clone(), Toy::from_int(4)], &[
                (&[w.clone(), Toy::from_int(-7)], "false"),
                (&[w.clone(), num(-0.0)], "true"),
                (&[w.clone(), num(0.5)], "error \"argument 0 is 0.5\""),
                (&[w, Value::str("4")], "error \"argument 0 is \\\"4\\\"\""),
            ]);
        }

        #[test]
        fn natives_that_are_the_first_argument() {
            let (by, w, h) = (Value::Address(CALL_FIRST), Value::Native(n_whole), Value::Native(n_half));
            check_words(&[by.clone(), w.clone(), Toy::from_int(4)], &[
                (&[by.clone(), w.clone(), Toy::from_int(3)], "false"),
                (&[by.clone(), h.clone(), num(3.0)], "1.5"),
                (&[by.clone(), w, Value::Nil], "error \"argument 0 is nil\""),
                (&[by, three_args(), num(3.0)], "3"),
                (&[Value::Native(n_count), h, num(3.0)], "2"),
            ]);
        }

        #[test]
        fn something_to_do_after_a_native() {
            let f = Value::Native(n_due);
            check_words(&[f.clone(), Toy::from_int(0)], &[
                (&[f.clone(), Toy::from_int(1)], "nil"),
                (&[f.clone(), Toy::from_int(2)], "error \"due\""),
                (&[f.clone(), Toy::from_int(0)], "nil"),
            ]);
            for mode in [JitMode::Off, JitMode::On] {
                let mut vm = toy(mode);
                let args = |n| [f.clone(), Toy::from_int(50_000), Toy::from_int(n), Value::Nil, Value::Nil];
                let g = repeat_of(3, 1);
                run_fn(&mut vm, g.clone(), &args(0)).unwrap();
                run_fn(&mut vm, g, &args(1)).unwrap();
                assert_eq!(vm.after_words, 50_000);
            }
        }

        /// A function that returns its first argument.
        fn three_args() -> Value {
            let mut b = Builder::<Toy>::new("first", 1, false);
            b.abc(Op::Return, 0, 2, 0);
            func(build(b))
        }
    };
}

macro_rules! floats {
    () => {
        #[test]
        fn one_argument() {
            check(n_floor, &[num(2.5)], &[
                (n_floor, &[num(-2.5)], "-3"),
                (n_floor, &[num(-0.0)], "-0"),
                (n_floor, &[num(f64::NAN)], "NaN"),
                (n_floor, &[num(1e300)], &format!("{}", 1e300)),
                (n_floor, &[Value::Nil], "error \"floor of Some(nil)\""),
            ]);
        }

        #[test]
        fn another_function_at_the_site() {
            check(n_floor, &[num(2.5)], &[(n_sqrt, &[num(6.25)], "2.5"), (n_count, &[num(6.25)], "1"), (n_floor, &[num(6.25)], "6")]);
        }

        #[test]
        fn results_that_are_not_finite() {
            check(n_sqrt, &[num(6.25)], &[
                (n_sqrt, &[num(-1.0)], "error \"domain\""),
                (n_sqrt, &[num(f64::INFINITY)], "inf"),
                (n_sqrt, &[num(f64::NAN)], "NaN"),
                (n_sqrt, &[num(0.0)], "0"),
            ]);
        }

        #[test]
        fn two_arguments() {
            check(n_min, &[num(2.5), num(1.5)], &[
                (n_min, &[num(0.0), num(-0.0)], "0"),
                (n_min, &[num(-0.0), num(0.0)], "-0"),
                (n_min, &[num(f64::NAN), num(1.0)], "NaN"),
                (n_min, &[num(1.0), num(f64::NAN)], "1"),
                (n_min, &[Value::str("x"), num(1.0)], "error \"not a number\""),
            ]);
        }

        /// A function the site does not expect with that many arguments.
        #[test]
        fn argument_counts() {
            check(n_min, &[num(2.5), num(1.5)], &[(n_floor, &[num(2.5), num(1.5)], "2")]);
        }
    };
}

macro_rules! integers {
    () => {
        #[test]
        fn integers_stay_integers() {
            let i = Value::Int;
            check(n_floor, &[i(7)], &[(n_floor, &[i(i64::MIN)], "-9223372036854775808i"), (n_floor, &[num(7.5)], "7")]);
            check(n_min, &[i(7), i(3)], &[
                (n_min, &[i(-1), i(i64::MAX)], "-1i"),
                (n_min, &[i(2), num(1.5)], "1.5"),
                (n_min, &[num(2.5), i(2)], "2i"),
            ]);
            check(n_sqrt, &[i(9)], &[(n_sqrt, &[i(16)], "4"), (n_sqrt, &[num(6.25)], "2.5"), (n_sqrt, &[i(-1)], "error \"domain\"")]);
        }
    };
}

macro_rules! float_words {
    () => {
        words!(false);
    };
}

macro_rules! integer_words {
    () => {
        words!(true);
    };
}

suite!(toy, floats float_words);
suite!(itoy, floats integers integer_words);
