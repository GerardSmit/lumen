const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let smoothed: number = 128;
    let tier: number = 4;
    let stable: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let phase: number = ((i & 511) | 0);
        let score: number = ((((((128 + (Math.imul(3, a) | 0)) | 0) + b) | 0) + (((phase < 128) ? 48 : ((phase < 256) ? ((-48) | 0) : 0)))) | 0);
        (smoothed = ((((((Math.imul(15, smoothed) | 0) + score) | 0)) / 16) | 0));
        if ((((stable === 0) && (smoothed > 139)) && (tier < 7))) {
            (tier = ((tier + 1) | 0));
            (stable = 18);
        }
        else {
            if ((((stable === 0) && (smoothed < 117)) && (tier > 0))) {
                (tier = ((tier - 1) | 0));
                (stable = 18);
            }
            else {
                (stable = (Math.max(0, ((stable - 1) | 0)) | 0));
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((((Math.imul(tier, 11) | 0) + (Math.imul(stable, 3) | 0)) | 0) + smoothed) | 0)))));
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
