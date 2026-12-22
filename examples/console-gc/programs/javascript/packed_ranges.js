function linear(a, first, last, stride) {
    let i = first;
    for (; i <= last; i += stride) a[i] = i;
    return i;
}
function mark(a, first, last, stride, value) {
    for (let i = first; i <= last; i += stride) a[i] = value;
}
function fold(a, end) {
    let sum = 0;
    for (let i = 0; i < end; i++) sum += a[i];
    return sum;
}
const bytes = new Uint8Array(53);
const middle = bytes.subarray(2, 51);
console.log(linear(middle, 2, 48, 3), linear(middle, 3, 3, 1), linear(middle, 3, 2, 1));
mark(middle, 1, 48, 4, -3);
console.log(fold(bytes, 53), bytes[0], bytes[3], bytes[50], bytes[51]);
const signed = new Int16Array(19);
mark(signed, 2, 18, 2, 65535);
console.log(fold(signed, 19), signed[18], fold(signed, 0));
const reals = new Float64Array([1e20, 1, -1e20, 0.125, 0.375, 0.25, 0.25]);
console.log(fold(reals, 7), fold(reals.subarray(1), 2) === -1e20);

function size(view) { return view.length; }
console.log(size(middle), size(middle));
middle.label = 'middle';
console.log(size(middle), middle.label);
Object.defineProperty(middle, 'length', { get() { return 12; } });
console.log(size(middle), size(bytes));
const source = new Uint8Array([2, 4, 6, 8]);
const part = source.subarray(1);
let total = 0;
for (const n of part) {
    if (n === 4) source[3] = 23;
    total += n;
}
console.log(total);

// Later iterations consume the previous store, including when input
// and output are the same view. An out-of-bounds gather midway through
// the range must resume without reapplying earlier writes.
function transform(out, lookup, end, threshold) {
    for (let i = 1; i < end; i++) {
        const old = out[i];
        const last = out[i - 1];
        out[i] = old < threshold ? Math.max(last, old) + 2 : last - 1;
    }
    for (let i = 1; i < end; i++) out[i] = out[i] + lookup[out[i - 1]];
}
const data = new Int32Array([1, 0, 3, 9, 0, 1, 7, 0, 9, 0]);
const weights = new Int16Array([0, 1, 2, 4, 8, 16, 32]);
transform(data, weights, data.length, 5);
console.log(data.join(','));
transform(data, data, data.length, 6);
console.log(data.join(','));
const maximum = Math.max;
Math.max = (left, right) => left + right + 1;
transform(data, weights, data.length, 10);
Math.max = maximum;
console.log(data.join(','));

// Exercise unaligned starts, both vector remainders and writes that
// must be seen by the next iteration through an overlapping view.
function addScaled(dst, src, first, end, scale) {
    let i = first;
    for (; i < end; i++) dst[i] += src[i] * scale;
    return i;
}
const lanes = new Float64Array(46);
const other = new Float64Array(43);
for (let i = 0; i < other.length; i++) other[i] = i * 0.25 - 2;
let stops = 0;
const dst = lanes.subarray(2, 45);
for (let n = 0; n <= 35; n++) stops += addScaled(dst, other, 3, 3 + n, n - 7);
console.log(stops, fold(lanes, lanes.length), lanes[4], dst[3], dst[37], dst[38]);
addScaled(dst, dst, 1, 38, 0.5);
addScaled(dst, lanes.subarray(1), 2, 38, 1);
console.log(fold(lanes, lanes.length), dst[18], dst[37]);
