const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let nodes: Int32Array = new Int32Array([((-19) | 0), 0, 7, 12, 21, 33, 39]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        (nodes[6] = ((a + 37) | 0));
        (nodes[3] = ((nodes[3] + ((b / 4) | 0)) | 0));
        for (let pass: number = 0; (pass < 3); (pass = ((pass + 1) | 0))) {
            for (let j: number = 0; (j < 6); (j = ((j + 1) | 0))) {
                let error: number = ((((nodes[((j + 1) | 0)] - nodes[j]) | 0) - 8) | 0);
                if ((j !== 0)) {
                    (nodes[j] = ((nodes[j] + ((error / 2) | 0)) | 0));
                }
                if ((j !== 5)) {
                    (nodes[((j + 1) | 0)] = ((nodes[((j + 1) | 0)] - ((error - ((error / 2) | 0)) | 0)) | 0));
                }
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((((((Math.imul(5, nodes[2]) | 0) + (Math.imul(7, nodes[4]) | 0)) | 0) + (Math.imul(11, nodes[6]) | 0)) | 0)))));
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
