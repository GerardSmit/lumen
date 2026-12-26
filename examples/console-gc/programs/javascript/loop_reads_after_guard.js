// The first multiplication needs a conversion. The loop must resume at the next index,
// even when the return value reuses the register of the counter.
function empty(a, out, limit) {
    for (let i = 0; i < limit; i++) {
        out.push(a[i] * 2);
        if (out.length > 4) break;
    }
}
function field(a, out, limit) {
    for (let i = 0; i < limit; i++) {
        out.push(a[i] * 2);
        if (out.length > 4) break;
    }
    return a.name;
}
function shared(a, out, limit) {
    for (let i = 0; i < limit; i++) {
        out.push(a[i] * 2);
        if (out.length > 4) break;
    }
    return a.name ? out : a;
}
for (const run of [empty, field, shared]) {
    const a = ["2", 4, 6], out = [];
    a.name = "result";
    console.log(String(run(a, out, 3)) + " / " + out.join(","));
}
