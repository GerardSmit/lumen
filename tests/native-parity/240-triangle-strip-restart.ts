const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let k0: number = ((-1) | 0);
    let k1: number = ((-1) | 0);
    let flipped: number = 0;
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let vertex: number = (((((b & 15) | 0)) === 15) ? ((-1) | 0) : (((Math.imul((((a + 32) | 0)), 4) | 0) + (((b & 3) | 0))) | 0));
        if ((vertex < 0)) {
            (k0 = (k1 = ((-1) | 0)));
            (flipped = 0);
        }
        else {
            if (((((k0 >= 0) && (k0 !== k1)) && (k0 !== vertex)) && (k1 !== vertex))) {
                (checksum = BigInt.asIntN(64, (checksum + BigInt((((((Math.imul(3, (((flipped !== 0) ? k1 : k0))) | 0) + (Math.imul(5, (((flipped !== 0) ? k0 : k1))) | 0)) | 0) + (Math.imul(7, vertex) | 0)) | 0)))));
            }
            if ((k0 >= 0)) {
                (flipped = ((flipped ^ 1) | 0));
            }
            (k0 = k1);
            (k1 = vertex);
        }
    }
    return checksum;
}

function main(): void {
    let directed: Int32Array = new Int32Array([((-32) | 0), 0, 0, 0, 0, 0, ((-32) | 0), 1, 0, 0, 0, 0, ((-32) | 0), 2, 0, 0, 0, 0, ((-32) | 0), 15, 0, 0, 0, 0, ((-32) | 0), 0, 0, 0, 0, 0, ((-32) | 0), 3, 0, 0, 0, 0, ((-31) | 0), 0, 0, 0, 0, 0]);
    if ((Run(directed) !== BigInt(62))) {
        throw new Error("Main returned " + 1);
    }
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
