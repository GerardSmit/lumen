const Records: number = 4093;

const Repetitions: number = 32;

function Run(input: Int32Array): bigint {
    let checksum: bigint = BigInt(0);
    let occupancy: Int32Array = new Int32Array(17);
    let openDoors: number = 1;
    let room: number = 0;
    (occupancy[room] = 1);
    for (let i: number = 0, offset: number = 0; (offset < input.length); (i = ((i + 1) | 0)), (offset = ((offset + 6) | 0))) {
        let a: number = input[offset];
        let b: number = input[((offset + 1) | 0)];
        let c: number = input[((offset + 2) | 0)];
        let next: number = (((((a + 32) | 0)) % 17) | 0);
        if (((((b & 3) | 0)) !== 0)) {
            let leaving: number = occupancy[room];
            (occupancy[room] = ((occupancy[room] - 1) | 0));
            if ((leaving === 1)) {
                (openDoors = ((openDoors - 1) | 0));
            }
            if (((() => { const prior = occupancy[next]; occupancy[next] = ((prior + 1) | 0); return prior; })() === 0)) {
                (openDoors = ((openDoors + 1) | 0));
            }
            (room = next);
        }
        else {
            if (((((c & 7) | 0)) === 0)) {
                if (((() => { const prior = occupancy[next]; occupancy[next] = ((prior + 1) | 0); return prior; })() === 0)) {
                    (openDoors = ((openDoors + 1) | 0));
                }
            }
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(openDoors)) * BigInt((BigInt(((room + 1) | 0)))))) + BigInt(occupancy[room]))))));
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
