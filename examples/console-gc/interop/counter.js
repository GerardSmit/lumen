let seed = nativeSum(1, 2);
let total = seed;
const empty = nativeBytes("");
const embedded = nativeBytes("A\0é");
const pair = nativeBytes("LM");
const measured = nativeBytes("LUM");

export function bytes(x) {
    return empty + embedded + pair + x;
}

export function lengthResult(x) {
    return measured + x;
}

export function add(x) {
    total = nativeSum(total, x);
    return total;
}

export function read(x) {
    return total + x;
}
