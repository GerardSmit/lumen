const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let node: number = 0;
    let flags: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let option: number = ((a & 3) | 0);
        if ((node === 0)) {
            (node = ((option === 0) ? 1 : 2));
        }
        else {
            if ((node === 1)) {
                (flags = ((flags | ((option === 1) ? 1 : 2)) | 0));
                (node = 3);
            }
            else {
                if ((node === 2)) {
                    (node = (((((flags & 1) | 0)) !== 0) ? 3 : 4));
                }
                else {
                    (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(node)) * BigInt((BigInt(((i + 1) | 0)))))) + BigInt(flags))))));
                    (node = (((((b & 3) | 0)) === 0) ? 0 : 2));
                    if (((((c & 7) | 0)) === 0)) {
                        (flags = 0);
                    }
                }
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(5, node) | 0) + flags) | 0)))));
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
