const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let meters: Int32Array = new Int32Array(8);
    let speed: Int32Array = new Int32Array([7, 11, 12, 14, 17, 18, 19, 23]);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let chosen: number = 0;
        for (let actor: number = 0; (actor < 8); (actor = ((actor + 1) | 0))) {
            (meters[actor] = ((meters[actor] + speed[actor]) | 0));
            if ((meters[actor] > meters[chosen])) {
                (chosen = actor);
            }
        }
        let cost: number = ((128 + (((a & 7) | 0))) | 0);
        if ((meters[chosen] >= cost)) {
            (meters[chosen] = ((meters[chosen] - cost) | 0));
            (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((chosen + 1) | 0)))) * BigInt((BigInt(((i + 1) | 0)))))))));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt(meters[chosen]))));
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
