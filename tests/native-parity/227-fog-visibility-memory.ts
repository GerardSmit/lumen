const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let lastSeen: Int32Array = new Int32Array(31);
    let known: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let cell: number = (((((a + 32) | 0)) % 31) | 0);
        let previous: number = lastSeen[cell];
        if (((((b & 3) | 0)) !== 0)) {
            if ((previous === 0)) {
                (known = ((known + 1) | 0));
            }
            (lastSeen[cell] = ((i + 1) | 0));
        }
        let age: number = ((((i + 1) | 0) - previous) | 0);
        let brightness: number = ((previous === 0) ? 0 : (Math.max(17, ((100 - age) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(brightness)) * BigInt((BigInt(((cell + 1) | 0)))))) + BigInt(known))))));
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
