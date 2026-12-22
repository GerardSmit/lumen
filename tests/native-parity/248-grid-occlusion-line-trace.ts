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
        let x: number = a;
        let y: number = b;
        let dx: number = (Math.abs(((c - x) | 0)) | 0);
        let dy: number = ((-(Math.abs(((d - y) | 0)) | 0)) | 0);
        let sx: number = ((x < c) ? 1 : ((-1) | 0));
        let sy: number = ((y < d) ? 1 : ((-1) | 0));
        let err: number = ((dx + dy) | 0);
        let visited: number = 0;
        let reached: boolean = false;
        while (true) {
            if (((((((((((Math.imul(13, x) | 0) + (Math.imul(7, y) | 0)) | 0) + e) | 0)) & 31) | 0)) === 0)) {
                break;
            }
            (visited = ((visited + 1) | 0));
            if (((x === c) && (y === d))) {
                (reached = true);
                break;
            }
            let twice: number = (Math.imul(2, err) | 0);
            if ((twice >= dy)) {
                (err = ((err + dy) | 0));
                (x = ((x + sx) | 0));
            }
            if ((twice <= dx)) {
                (err = ((err + dx) | 0));
                (y = ((y + sy) | 0));
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(((reached ? 19 : 1)), visited) | 0)))));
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
