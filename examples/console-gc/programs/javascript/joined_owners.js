function captured(n) {
    let a = "prefix used by a closure";
    const get = () => a;
    const saved = [];
    for (let i = 0; i < n; ++i) {
        if (i % 7 === 0) saved.push({ s: get() });
        a += i + ":" + (i % 2 ? "-" : "ü");
    }
    const before = a;
    a += a + ":" + a;
    return [a.length, before.length, a === before + before + ":" + before,
        saved.map(box => box.s.length).join("/")].join(",");
}
function failed(n) {
    let a = "prefix that cannot be a short string";
    const bad = { toString() { throw "stop"; } };
    let failedAt = -1;
    for (let i = 0; i < n; ++i) {
        try {
            a += i + ":more" + (i === 50 ? bad : i) + "!";
        } catch (e) {
            if (e !== "stop") throw e;
            failedAt = a.length;
        }
    }
    return [a.length, failedAt, a.indexOf("50:more"), a.slice(-8)].join(",");
}
console.log(captured(80));
console.log(failed(80));
