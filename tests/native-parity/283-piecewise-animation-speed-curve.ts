const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let time: number = (((Math.imul((((a + 32) | 0)), 4) | 0) + (((b & 3) | 0))) | 0);
        let travel: number = 0;
        if ((time < 64)) {
            (travel = (((Math.imul(time, time) | 0) / 16) | 0));
        }
        else {
            if ((time < 192)) {
                (travel = (((Math.imul(8, time) | 0) - 256) | 0));
            }
            else {
                let remaining: number = ((256 - time) | 0);
                (travel = ((1536 - (((Math.imul(remaining, remaining) | 0) / 16) | 0)) | 0));
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(travel)) * BigInt((BigInt(((c + 33) | 0)))))) + BigInt(time))))));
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
