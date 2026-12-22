// The same sites see different widths, signedness and a clamping fallback.
function update(a) {
    let sum = 0;
    for (let i = 0; i < 6; i++) {
        a[i] = i * 129.5 - 260;
        sum += a[i];
    }
    return sum;
}
console.log(update(new Float64Array(6)), update(new Float32Array(6)));
console.log(update(new Int32Array(6)), update(new Uint32Array(6)));
console.log(update(new Int16Array(6)), update(new Uint16Array(6)));
console.log(update(new Int8Array(6)), update(new Uint8Array(6)), update(new Uint8ClampedArray(6)));
console.log(update([0, 0, 0, 0, 0, 0]));

const storage = new Float64Array(9);
storage[0] = 100;
storage[8] = 200;
const windowed = storage.subarray(1, 7);
console.log(update(windowed), storage[1], storage[6]);
for (let i = -1; i <= 6; ++i) windowed[i] = i + 0.25;
console.log(storage[0], storage[1], storage[6], storage[7], storage[8]);
const shifted = storage.subarray(2, 8);
for (let i = 0; i < 6; ++i) shifted[i] = windowed[i] + 1;
console.log(shifted[5], storage[7]);

// An edit through the backing buffer can move the allocation, then
// invalidate every view. Both accesses use the same compiled loop.
const backing = new ArrayBuffer(64, { maxByteLength: 8192 });
const fixed = new Float64Array(backing, 8, 6);
console.log(update(fixed));
backing.resize(8192);
console.log(update(fixed), new Float64Array(backing)[1]);
const transferred = backing.transfer();
for (let i = 0; i < 6; i++) fixed[i] = 123;
console.log(fixed[0] === undefined, new Float64Array(transferred)[1]);

function sumProducts(x, y, out, scale, n) {
    for (let i = 0; i < n; i++) out[i] = x[i] + scale * y[i];
}
const input = new Float64Array(35);
for (let i = 0; i < input.length; i++) input[i] = 0.5 * i;
const output = new Float64Array(35);
sumProducts(input, input, output, 3, 35);
console.log(output[0], output[17], output[34]);
sumProducts(input, output, output.subarray(1), -0.5, 34);
console.log(output[1], output[2], output[3]);
// Exact aliasing is safe. Empty, one-element and fractional bounds must
// retain the same exit test as the original source loop.
sumProducts(input, input, input, 1, 0);
sumProducts(input, input, input, -1, 1);
sumProducts(input, input, input, 1, 6);
sumProducts(input, input, input, 2, 2.5);
console.log(input[0], input[1], input[2], input[3], input[5], input[6]);

function convert(a, x) {
    for (let i = 0; i < 4; i++) a[i] = x + i;
    return a[0] + a[1] + a[2] + a[3];
}
console.log(convert(new Int32Array(4), 4294967294.5), convert(new Uint32Array(4), -2.5));
console.log(convert(new Uint8Array(4), NaN), convert(new Int16Array(4), Infinity));
