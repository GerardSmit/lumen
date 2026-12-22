const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let f: number = input[((offset + 5) | 0)];
        let x: Int32Array = new Int32Array([0, ((17 + (((a & 15) | 0))) | 0), ((21 + (((b & 15) | 0))) | 0), ((c & 7) | 0)]);
        let heightScale: number = (((((i & 63) | 0)) === 0) ? 0 : 1);
        let y: Int32Array = new Int32Array([0, (Math.imul((((d & 7) | 0)), heightScale) | 0), (Math.imul((((9 + (((e & 15) | 0))) | 0)), heightScale) | 0), (Math.imul((((19 + (((f & 15) | 0))) | 0)), heightScale) | 0)]);
        let area: number = 0;
        let momentX: number = 0;
        let momentY: number = 0;
        for (let k: number = 0; (k < 4); (k = ((k + 1) | 0))) {
            let end: number = (((((k + ((((((i & 1) | 0)) === 0) ? 1 : 3))) | 0)) & 3) | 0);
            let wedge: number = (((Math.imul(x[k], y[end]) | 0) - (Math.imul(x[end], y[k]) | 0)) | 0);
            (area = ((area + wedge) | 0));
            (momentX = ((momentX + (Math.imul(wedge, (((x[k] + x[end]) | 0))) | 0)) | 0));
            (momentY = ((momentY + (Math.imul(wedge, (((y[k] + y[end]) | 0))) | 0)) | 0));
        }
        if ((area === 0)) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(5, ((((((((((x[0] + x[1]) | 0) + x[2]) | 0) + x[3]) | 0)) / 4) | 0))) | 0)))));
        }
        else {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((((((Math.imul(3, (Math.abs(area) | 0)) | 0) + (Math.imul(5, (((momentX / ((Math.imul(3, area) | 0))) | 0))) | 0)) | 0) + (Math.imul(7, (((momentY / ((Math.imul(3, area) | 0))) | 0))) | 0)) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let input: Int32Array = new Int32Array((Math.imul(Records, 6) | 0));
    let state: number = 1987;
    for (let i: number = 0; (i < input.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (input[i] = ((((((state >>> 26) >>> 0)) | 0) - 32) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Repetitions); (rep = ((rep + 1) | 0))) {
        (checksum = BigInt.asIntN(64, (checksum + Run(input))));
    }
    console.log(String(checksum));
    return;
}

main();
