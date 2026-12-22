function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let latitude: number = (((Math.imul(7, x[i]) | 0) + (((x[((i + 1) | 0)] & 7) | 0))) | 0);
        let longitude: number = (Math.imul(11, x[((i + 1) | 0)]) | 0);
        while (((latitude > 90) || (latitude < ((-90) | 0)))) {
            (latitude = ((latitude > 90) ? ((180 - latitude) | 0) : ((((-180) | 0) - latitude) | 0)));
            (longitude = ((longitude + 180) | 0));
        }
        (longitude = ((longitude % 360) | 0));
        (longitude = ((longitude < ((-180) | 0)) ? ((longitude + 360) | 0) : ((longitude >= 180) ? ((longitude - 360) | 0) : longitude)));
        if (((latitude === 90) || (latitude === ((-90) | 0)))) {
            (longitude = 0);
        }
        (hash = Mix(Mix(hash, latitude), longitude));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([12, 6, ((-13) | 0), 1, 13, 0, ((-13) | 0), 0, 39, ((-50) | 0), ((-40) | 0), 17, 60, 64]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490422;
    let block: Int32Array = new Int32Array(147);
    for (let length: number = 21; (length <= block.length); (length = ((length + 1) | 0))) {
        for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
            (state = ((state ^ ((state << 13) >>> 0)) >>> 0));
            (state = ((state ^ ((state >>> 17) >>> 0)) >>> 0));
            (state = ((state ^ ((state << 5) >>> 0)) >>> 0));
            (block[i] = (((((((((state >>> 8) >>> 0)) % 129) >>> 0)) | 0) - 64) | 0));
        }
        (checksum = Mix(checksum, (Run(block.subarray(0, (0 + length))) | 0)));
    }
    console.log(String(checksum));
    return;
}

main();
