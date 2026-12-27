// A fixed view can lose its last element while its first one still fits.
// The open-ended view of the same bytes must keep working in that case.
function views(buffer, fixed, tracking, empty, move) {
    const sizes = [24, 10, 7, 4, 2, 0, 12, 32];
    let result = 0;
    for (let i = 0; i < sizes.length + 2; ++i) {
        if (i < sizes.length) buffer.resize(sizes[i]);
        if (i === sizes.length) {
            if (move) {
                const next = new Uint16Array(buffer.transfer(40));
                result += next[2] + next[3] + next.length;
                next[2] = 900;
            } else {
                buffer.transferToFixedLength(0);
            }
        }
        tracking[0] = 20 + i;
        fixed[0] = 40 + i;
        empty[0] = 60 + i;
        result += fixed.length * 3 + tracking.length * 5 + empty.length * 7;
        for (let j = 0; j < 15; ++j) {
            const a = fixed[j], b = tracking[j];
            result += (a === undefined ? -1 : a) + (b === undefined ? -2 : b);
            tracking[j] = j + 1;
        }
        if (empty[0] !== undefined || fixed[4] !== undefined) throw new Error("past end");
    }
    return result;
}
for (let move = 0; move < 2; ++move) {
    const b = new ArrayBuffer(16, {maxByteLength: 48});
    console.log(views(b, new Uint16Array(b, 4, 4), new Uint16Array(b, 4), new Uint16Array(b, 4, 0), move));
}

function resizeDuringScan(a) {
    let total = 0;
    for (let i = 0; i < a.length; ++i) {
        if (i === 0) a.push(7, 8);
        if (i === 1) total += a.pop();
        if (i === 2) a.splice(3, 2, 30, 40, 50);
        if (i === 4) a.length = 6;
        total += a[i];
    }
    let seen = "";
    a.forEach((value, i) => {
        seen += value + ",";
        if (i === 0) a.push(90);
        if (i === 1) a.splice(2, 1);
        if (i === 2) a.length = 4;
    });
    return total + "/" + seen + "/" + a.length;
}
console.log(resizeDuringScan([1, 2, 3, 4, 5, 6]));

function grow(a, n) {
    let total = 0;
    if (a.pop() !== undefined) throw new Error("empty pop");
    for (let i = 0; i < n; ++i) total += a.push(i + 1);
    for (let i = 0; i < n; ++i) total += a.pop() * (i + 1);
    return total + "/" + a.length + "/" + (a.pop() === undefined);
}
console.log(grow([], 0));
console.log(grow([], 257));

function codes(s, other) {
    let total = 0;
    for (let i = -1; i <= s.length; ++i) {
        const code = s.charCodeAt(i);
        total += code === code ? code : -1;
    }
    return s.length + "/" + total + "/" + (s === other);
}
function texts(left, right, flat) {
    const joined = left + right;
    const part = ("prefix" + joined + "suffix").substring(6, 6 + flat.length);
    return [codes(flat, joined), codes(joined, part), codes(part, flat), codes(part, right)].join(" ");
}
console.log(texts("abc", "def", "abcdef"));
console.log(texts("01234567".repeat(32), "01234567".repeat(48), "01234567".repeat(80)));
console.log(texts("ab\u03bb", "cd\ud83d\ude03", "ab\u03bbcd\ud83d\ude03"));
console.log(texts("", "", ""));

function rest(a, b, ...tail) {
    return tail.length + "/" + tail[0] + "/" + tail[tail.length - 1];
}
console.log([rest(), rest(1, 2), rest(1, 2, 3), rest(1, 2, 3, 4, 5)].join(" "));
