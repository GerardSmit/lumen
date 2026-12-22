function Run(data: Int32Array): bigint {
    let calendars: (boolean)[][] = Array.from({ length: 8 }, () => new Array<boolean>(64).fill(false));
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let room: number = ((data[i] & 7) | 0);
        let start: number = (((((data[i] >> 2) | 0)) & 31) | 0);
        let duration: number = ((1 + (((data[(((((i + 257) | 0)) & 1023) | 0)] >> 5) | 0))) | 0);
        if (((((i & 63) | 0)) === 0)) {
            for (let period: number = 0; (period < 64); (period = ((period + 1) | 0))) {
                (calendars[room][period] = false);
            }
        }
        let slot: number = start;
        while (((slot < ((start + duration) | 0)) && (!calendars[room][slot]))) {
            (slot = ((slot + 1) | 0));
        }
        if ((slot !== ((start + duration) | 0))) {
            continue;
        }
        for ((slot = start); (slot < ((start + duration) | 0)); (slot = ((slot + 1) | 0))) {
            (calendars[room][slot] = true);
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt((Math.imul((Math.imul((((i + 1) | 0)), (((room + 1) | 0))) | 0), duration) | 0)))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 288319;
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
