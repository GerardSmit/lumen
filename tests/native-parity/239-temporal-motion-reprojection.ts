const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let previousX: number = 0;
    let previousY: number = 0;
    let history: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let e: number = input[((offset + 4) | 0)];
        let pixelX: number = ((a + 32) | 0);
        let pixelY: number = ((b + 32) | 0);
        let movingX: number = ((((pixelX - previousX) | 0) - (((c & 3) | 0))) | 0);
        let movingY: number = ((((pixelY - previousY) | 0) + (((d & 3) | 0))) | 0);
        let error: number = (((Math.abs(movingX) | 0) + (Math.abs(movingY) | 0)) | 0);
        let fresh: number = ((e + 32) | 0);
        (history = ((error < 24) ? ((((((Math.imul(7, Math.min(Math.max(history, ((fresh - 9) | 0)), ((fresh + 9) | 0))) | 0) + fresh) | 0)) / 8) | 0) : fresh));
        (previousX = pixelX);
        (previousY = pixelY);
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(history)) * BigInt((BigInt(((error + 1) | 0)))))))));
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
