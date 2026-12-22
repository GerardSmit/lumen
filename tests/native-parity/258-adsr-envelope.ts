const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let stage: number = 0;
    let level: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        if (((((a & 31) | 0)) === 0)) {
            (stage = 1);
        }
        if (((((b & 15) | 0)) === 0)) {
            (stage = 4);
        }
        switch (stage) {
            case 1:
            {
                (level = (Math.min(255, ((level + 19) | 0)) | 0));
                if ((level === 255)) {
                    (stage = 2);
                }
                break;
            }
            case 2:
            {
                (level = (Math.max(117, ((level - 9) | 0)) | 0));
                if ((level === 117)) {
                    (stage = 3);
                }
                break;
            }
            case 4:
            {
                (level = (Math.max(0, ((level - 7) | 0)) | 0));
                if ((level === 0)) {
                    (stage = 0);
                }
                break;
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(level)) * BigInt((BigInt(((c + 33) | 0)))))) + BigInt(stage))))));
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
