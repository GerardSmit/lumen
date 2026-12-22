function Run(data: Int32Array): bigint {
    let calendars: (boolean)[][] = Array.from({ length: 4 }, () => new Array<boolean>(64).fill(false));
    for (let channel: number = 0; (channel < 4); (channel = ((channel + 1) | 0))) {
        for (let slot: number = 0; (slot < 64); (slot = ((slot + 1) | 0))) {
            let local: number = (((((slot + (Math.imul(7, channel) | 0)) | 0)) & 31) | 0);
            (calendars[channel][slot] = (((local >= 5) && (local < 24)) && ((((slot & 7) | 0)) !== 0)));
        }
    }
    let checksum: bigint = BigInt(0);
    let time: number = 0;
    for (const arrival of data) {
        (time = ((time + ((arrival & 63) | 0)) | 0));
        let channel: number = ((arrival >> 6) | 0);
        let due: number = time;
        while ((!calendars[channel][((due & 63) | 0)])) {
            (due = ((due + 1) | 0));
        }
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((channel + 1) | 0)))) * BigInt((BigInt(((due + (Math.imul((((due - time) | 0)), 13) | 0)) | 0)))))))));
    }
    return checksum;
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 259559;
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
