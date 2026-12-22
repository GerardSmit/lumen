const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let colors: Int32Array = new Int32Array([0, 80123, 243767, 460312, 563209, 680004, 795343, 999999]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let targetR: number = ((a + 32) | 0);
        let targetG: number = ((b + 32) | 0);
        let targetB: number = ((c + 32) | 0);
        let best: number = 0;
        let least: number = 100000;
        for (let p: number = 0; (p < 8); (p = ((p + 1) | 0))) {
            let color: number = colors[p];
            let dr: number = ((targetR - (((Math.imul(64, (((color / 10000) | 0))) | 0) / 100) | 0)) | 0);
            let dg: number = ((targetG - (((Math.imul(64, (((((color / 100) | 0) % 100) | 0))) | 0) / 100) | 0)) | 0);
            let db: number = ((targetB - (((Math.imul(64, (((color % 100) | 0))) | 0) / 100) | 0)) | 0);
            let error: number = (((((Math.imul(dr, dr) | 0) + (Math.imul((Math.imul(2, dg) | 0), dg) | 0)) | 0) + (Math.imul(db, db) | 0)) | 0);
            if ((error < least)) {
                (best = p);
                (least = error);
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((best + 1) | 0)), (((least + 1) | 0))) | 0)))));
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
