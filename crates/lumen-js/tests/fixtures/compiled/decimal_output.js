function spell(x) {
    return [x.toString(), `${x}`, x.toFixed(2), x.toExponential(), x.toPrecision(3)].join("|");
}
for (let i = 0; i < 300; ++i) spell(i - 100);
for (const x of [-0, 15, -1.125, 1e-7, 1e21, Infinity, NaN]) console.log(spell(x));
console.log([(1.005).toFixed(2), (1000000000000000128).toFixed(0),
    (1).toPrecision(100.9).length, (-0.001).toFixed(2), (5e-324).toExponential(2)].join("|"));
console.log(JSON.stringify([1e-6, 1e-7, -0, 1e21, 2 ** -25, 9007199254740992]));
try { (NaN).toFixed(101); } catch (e) { console.log(e.name); }
