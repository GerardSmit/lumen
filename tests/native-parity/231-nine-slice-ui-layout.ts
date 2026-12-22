const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: number = 2166136261;
    let x: Int32Array = new Int32Array(4);
    let y: Int32Array = new Int32Array(4);
    (x[0] = (y[0] = 0));
    for (let offset: number = 0; (offset < input.length); (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let f: number = input[((offset + 5) | 0)];
        let width: number = ((a + 33) | 0);
        let height: number = ((b + 33) | 0);
        let left: number = ((2 + (((c & 7) | 0))) | 0);
        let right: number = ((2 + (((d & 7) | 0))) | 0);
        let top: number = ((2 + (((e & 7) | 0))) | 0);
        let bottom: number = ((2 + (((f & 7) | 0))) | 0);
        (x[1] = (Math.min(width, left) | 0));
        (x[2] = (Math.max(x[1], ((width - right) | 0)) | 0));
        (x[3] = width);
        (y[1] = (Math.min(height, top) | 0));
        (y[2] = (Math.max(y[1], ((height - bottom) | 0)) | 0));
        (y[3] = height);
        for (let row: number = 0; (row < 3); (row = ((row + 1) | 0))) {
            for (let column: number = 0; (column < 3); (column = ((column + 1) | 0))) {
                (checksum = Mix(checksum, x[column]));
                (checksum = Mix(checksum, y[row]));
                (checksum = Mix(checksum, ((x[((column + 1) | 0)] - x[column]) | 0)));
                (checksum = Mix(checksum, ((y[((row + 1) | 0)] - y[row]) | 0)));
            }
        }
    }
    return BigInt(checksum);
}

function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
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
