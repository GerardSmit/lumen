const Records: number = 4101;

const Repetitions: number = 64;

function Scan(input: Int32Array): bigint {
    let sum: bigint = BigInt(0);
    for (let i: number = 0; (i < input.length); (i = ((i + 6) | 0))) {
        let a: number = input[i];
        let b: number = input[((i + 1) | 0)];
        let c: number = input[((i + 2) | 0)];
        let d: number = input[((i + 3) | 0)];
        let e: number = input[((i + 4) | 0)];
        let f: number = input[((i + 5) | 0)];
        let index: number = ((((((((((a + 32) | 0)) << 12) | 0)) | ((((((b + 32) | 0)) << 6) | 0))) | 0) | (((c + 32) | 0))) | 0);
        let plane: number = 0;
        let offset: number = 0;
        ([plane, offset] = (((_a: number, _b: number) => [((_a / _b) | 0), ((_a % _b) | 0)] as [number, number])(index, (Math.imul(113, 37) | 0))).cloneValue());
        let row: number = 0;
        let column: number = 0;
        ([row, column] = (((_a: number, _b: number) => [((_a / _b) | 0), ((_a % _b) | 0)] as [number, number])(offset, 113)).cloneValue());
        (sum = BigInt.asIntN(64, (sum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(plane)) * BigInt(d))) + BigInt((Math.imul(row, e) | 0)))) + BigInt((Math.imul(column, f) | 0)))))));
    }
    return sum;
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
        (checksum = BigInt.asIntN(64, (checksum + Scan(input))));
    }
    console.log(String(checksum));
    return;
}

main();
