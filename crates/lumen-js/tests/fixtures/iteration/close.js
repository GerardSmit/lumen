function* sequence(box) {
    try { yield 1; yield 2; yield 3; }
    finally {
        box.cleaned++;
        if (box.fail) throw "close";
        yield 4;
        box.finished++;
    }
}
function leave(g, how) {
    let sum = 0;
    for (const x of g) {
        sum += x;
        if (x === 2) {
            if (how === 1) break;
            if (how === 2) return "return" + sum;
            if (how === 3) throw "body";
        }
    }
    return sum;
}
let total = 0;
const warm = {cleaned: 0, finished: 0};
for (let i = 0; i < 600; i++) total += leave(sequence(warm), 0);
const out = [total, warm.cleaned, warm.finished];
for (const fail of [false, true]) {
    for (const how of [1, 2, 3]) {
        const box = {cleaned: 0, finished: 0, fail}, g = sequence(box);
        try { out.push(leave(g, how)); } catch (e) { out.push(e); }
        if (typeof $262 !== "undefined") $262.gc();
        else if (typeof gc === "function") gc();
        out.push(box.cleaned, g.next().done, box.finished);
    }
}
out.join("|")
