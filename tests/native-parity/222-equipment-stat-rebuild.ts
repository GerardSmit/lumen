const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let modifiers: Int32Array = new Int32Array(9);
    let age: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let d: number = input[((offset + 3) | 0)];
        let slot: number = (((((a + 32) | 0)) % 9) | 0);
        (modifiers[slot] = (((((b & 7) | 0)) === 0) ? 0 : c));
        if ((((age = ((age + 1) | 0)) === 17) || ((((d & 7) | 0)) === 0))) {
            let additive: number = 0;
            let scaled: number = 16;
            for (let j: number = 0; (j < 9); (j = ((j + 1) | 0))) {
                if (((((j & 1) | 0)) === 0)) {
                    (additive = ((additive + modifiers[j]) | 0));
                }
                else {
                    (scaled = ((scaled + ((modifiers[j] / 4) | 0)) | 0));
                }
            }
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((100 + additive) | 0)), (Math.max(1, scaled) | 0)) | 0)))));
            (age = 0);
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(modifiers[slot]))));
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
