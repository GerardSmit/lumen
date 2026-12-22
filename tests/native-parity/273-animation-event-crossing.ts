const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let time: number = 0;
    let markers: Int32Array = new Int32Array([7, 23, 47, 53]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let advanced: number = ((1 + (((a & 15) | 0))) | 0);
        let end: number = ((time + advanced) | 0);
        for (let marker: number = 0; (marker < 4); (marker = ((marker + 1) | 0))) {
            let eventTime: number = markers[marker];
            if ((eventTime <= time)) {
                (eventTime = ((eventTime + 64) | 0));
            }
            if ((eventTime <= end)) {
                (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((marker + 1) | 0)))) * BigInt((BigInt(((i + 1) | 0)))))))));
            }
        }
        (time = ((end % 64) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul(time, (((b + 33) | 0))) | 0)))));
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
