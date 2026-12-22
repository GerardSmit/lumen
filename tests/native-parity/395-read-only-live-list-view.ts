function Run(data: Int32Array): bigint {
    let mutable: (number)[] = Array.from(data.slice(0, 64));
    let readOnly: (number)[] = mutable;
    let checksum: bigint = BigInt(0);
    for (let i: number = 64; (i < data.length); (i = ((i + 1) | 0))) {
        let slot: number = ((data[i] & 63) | 0);
        if (((((i & 7) | 0)) === 0)) {
            mutable.splice(slot, 0, data[i]);
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), (((readOnly.length + readOnly[((slot + 1) | 0)]) | 0))) | 0)))));
            mutable.splice(0, 1);
        }
        else {
            (mutable[slot] = ((mutable[slot] ^ data[i]) | 0));
            (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((((i + 1) | 0)), readOnly[(((((slot + 11) | 0)) & 63) | 0)]) | 0)))));
        }
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 284005;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
