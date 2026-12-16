//! Floating-point conversions and comparison guards in the shared JIT.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

#[test]
fn single_precision_conversions_and_unordered_comparisons() {
    let Some(dll) = dotnet::build("cil-scalar", r#"
using System;
class P {
    static int Compare(float a, float b) {
        int mask = 0;
        if (a == b) mask |= 1;
        if (a != b) mask |= 2;
        if (a <  b) mask |= 4;
        if (a <= b) mask |= 8;
        if (a >  b) mask |= 16;
        if (a >= b) mask |= 32;
        return mask;
    }
    static int Signed(float x) => (int)x;
    static uint Unsigned(float x) => (uint)x;
    static float Round(int i) => (float)i;
    static int Checked(float x) => checked((int)x);
    static int Main() {
        if (Compare(float.NaN, 1) != 2 || Compare(1, float.NaN) != 2) return 1;
        if (Compare(+0f, -0f) != 41 || Compare(1, 2) != 14 || Compare(2, 1) != 50) return 2;
        if (Signed(-3.75f) != -3 || Signed(3.75f) != 3 || Signed(float.NaN) != 0) return 3;
        if (Signed(float.PositiveInfinity) != int.MaxValue || Signed(float.NegativeInfinity) != int.MinValue) return 4;
        if (Unsigned(-1) != 0 || Unsigned(float.PositiveInfinity) != uint.MaxValue || Unsigned(float.NaN) != 0) return 5;
        if (Round(16777217) != 16777216f || Round(-16777219) != -16777220f) return 6;
        try { Checked(float.NaN); return 7; } catch (OverflowException) {}
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}

#[test]
fn double_precision_ordered_and_unordered_comparisons() {
    let Some(dll) = dotnet::build("cil-scalar", r#"
class P {
    static int Compare(double x, double y) {
        int mask = 0;
        if (x == y) mask |= 1;
        if (x != y) mask |= 2;
        if (x <  y) mask |= 4;
        if (x <= y) mask |= 8;
        if (x >  y) mask |= 16;
        if (x >= y) mask |= 32;
        return mask;
    }
    static bool AtMost(double x, double y) => x <= y;
    static int Main() {
        if (Compare(double.NaN, 1) != 2 || Compare(1, double.NaN) != 2) return 1;
        if (Compare(+0d, -0d) != 41 || Compare(1, 2) != 14 || Compare(2, 1) != 50) return 2;
        if (Compare(1.0, 1.0 + 1e-12) != 14) return 3;
        if (AtMost(double.NaN, 1) || AtMost(1, double.NaN) || !AtMost(1, 1)) return 4;
        return 0;
    }
}
"#) else { return };
    for mode in ["off", "eager"] {
        let r = dotnet::run(&dll, Some(mode), Duration::from_secs(60));
        assert_eq!(r.code, 0, "{mode}: {}{}", r.stdout, r.stderr);
    }
}
