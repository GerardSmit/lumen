function Percentile(counts: Int32Array, total: number): number {
    let rank: number = (((Math.imul(total, 95) | 0) / 100) | 0);
    let bucket: number = 0;
    while ((rank >= counts[bucket])) {
        (rank = ((rank - counts[(bucket++)]) | 0));
    }
    return bucket;
}

function Run(data: Int32Array, calibrationShift: number): bigint {
    let counts: Int32Array = new Int32Array(19);
    let checksum: bigint = BigInt(0);
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        let latency: number = (((((1 + (((Math.imul(data[i], data[i]) | 0)) >>> 0)) >>> 0)) << calibrationShift) >>> 0);
        (() => { const _increment1 = (() => { const _reference2 = counts; const _reference2Index = Math.max(0, 31 - Math.clz32(latency)); return { get value(): number { return _reference2[_reference2Index]; }, set value(_reference2Value: number) { _reference2[_reference2Index] = _reference2Value; } }; })(); const prior = _increment1.value; _increment1.value = ((prior + 1) | 0); return _increment1.value; })();
        if (((((i & 63) | 0)) !== 63)) {
            continue;
        }
        let bucket: number = Percentile(counts, ((i + 1) | 0));
        (checksum = BigInt.asIntN(64, (checksum + BigInt.asIntN(64, (BigInt((BigInt(((i + 1) | 0)))) * (BigInt.asIntN(64, (1n << BigInt(bucket & 63)))))))));
    }
    return checksum;
}

function main(): void {
    let directed: Int32Array = new Int32Array(19);
    (directed[4] = 58);
    (directed[12] = 6);
    if ((Percentile(directed, 64) !== 12)) {
        throw new Error("Main returned " + 1);
    }
    (directed[4] = ((directed[4] + 64) | 0));
    if ((Percentile(directed, 128) !== 4)) {
        throw new Error("Main returned " + 1);
    }
    let data: Int32Array = new Int32Array(1024);
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
            (data[i] = (((value3: number) => ((value3 >= 58) && (value3 < 64)))(i) ? ((90 + (Math.imul(rep, 3) | 0)) | 0) : (((((i < 128) ? 4 : 16)) + (((rep & 3) | 0))) | 0)));
        }
        (checksum = BigInt.asIntN(64, (checksum + Run(data, ((rep >> 2) | 0)))));
    }
    console.log(String(checksum));
    return;
}

main();
