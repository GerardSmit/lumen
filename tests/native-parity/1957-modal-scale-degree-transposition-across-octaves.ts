function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let tones: Int32Array = new Int32Array([0, 2, 4, 5, 7, 9, 11, 0, 2, 3, 5, 7, 8, 10]);
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let tonic: number = x[i];
        let degree: number = x[((i + 1) | 0)];
        let mode: number = ((x[((i + 2) | 0)] & 1) | 0);
        let octave: number = ((degree / 7) | 0);
        let index: number = ((degree % 7) | 0);
        if ((index < 0)) {
            (index = ((index + 7) | 0));
            (octave = ((octave - 1) | 0));
        }
        let pitch: number = ((((tonic + (Math.imul(12, octave) | 0)) | 0) + tones[(((Math.imul(7, mode) | 0) + index) | 0)]) | 0);
        (hash = Mix(Mix(Mix(hash, pitch), octave), index));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([3, ((-1) | 0), 0, 3, ((-7) | 0), 0, 3, ((-8) | 0), 0, 3, 2, 1, 3, 2, 0, 13, 13, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490644;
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
