import * as binary from "./support/binary.ts";

function Rotate(data: Int32Array, offset: number): void {
    if ((data.length === 0)) {
        return;
    }
    (offset = ((offset % data.length) | 0));
    if ((offset < 0)) {
        (offset = ((offset + data.length) | 0));
    }
    if ((offset === 0)) {
        return;
    }
    data.subarray(0, offset).reverse();
    data.subarray(offset).reverse();
    data.reverse();
}

function main(): void {
    let directed: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5]);
    Rotate(directed, 2);
    if ((!binary.arrayEqual(directed.subarray(), new Int32Array([2, 3, 4, 5, 0, 1])))) {
        throw new Error("Main returned " + 1);
    }
    Rotate(directed, ((-2) | 0));
    if ((!binary.arrayEqual(directed.subarray(), new Int32Array([0, 1, 2, 3, 4, 5])))) {
        throw new Error("Main returned " + 1);
    }
    let data: Int32Array = new Int32Array(1024);
    let state: number = 275377;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let offsets: Int32Array = new Int32Array([0, 1, ((-1) | 0), 1024, 1025, ((-1025) | 0), 256, ((-128) | 0)]);
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        let offset: number = offsets[((rep % offsets.length) | 0)];
        Rotate(data, offset);
        for (const value of data) {
            (checksum = (Math.imul((((checksum ^ (value >>> 0)) >>> 0)), 16777619) >>> 0));
        }
        Rotate(data, ((-offset) | 0));
    }
    console.log(String(checksum));
    return;
}

main();
