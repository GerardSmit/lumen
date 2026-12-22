// Signed zeros, infinities and small arguments of the functions with cancelling terms.
const show = x => Object.is(x, -0) ? "-0" : String(x);
for (const f of [Math.asinh, Math.atanh, Math.expm1, Math.log1p]) {
    console.log([-0, 0, 1e-17, -1e-17, NaN].map(x => show(f(x))).join(" "));
}
console.log(show(Math.asinh(-Infinity)), show(Math.asinh(Infinity)), show(Math.asinh(1e300) > 690));
console.log(show(Math.acosh(1)), show(Math.acosh(0.5)), show(Math.acosh(Infinity)));
console.log(show(Math.atanh(1)), show(Math.atanh(-1)), show(Math.atanh(2)));
console.log(show(Math.expm1(-Infinity)), show(Math.log1p(-1)), show(Math.log1p(-2)));
