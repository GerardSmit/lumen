function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (((block + 7) | 0) < n); (block = ((block + 8) | 0))) {
        let at: number = (((Math.abs(x[block]) | 0) % 7) | 0);
        let own: number = 0;
        let opponents: number = 0;
        for (let slot: number = 0; (slot < 7); (slot = ((slot + 1) | 0))) {
            let value: number = x[((((block + 1) | 0) + slot) | 0)];
            if ((value > 0)) {
                (own = ((own | ((1 << slot) | 0)) | 0));
            }
            else {
                if ((value < 0)) {
                    (opponents = ((opponents | ((1 << slot) | 0)) | 0));
                }
            }
        }
        let captured: number = 0;
        if ((((((((own | opponents) | 0)) & (((1 << at) | 0))) | 0)) === 0)) {
            for (let dir: number = ((-1) | 0); (dir <= 1); (dir = ((dir + 2) | 0))) {
                let run: number = 0;
                let current: number = ((at + dir) | 0);
                while ((((current >= 0) && (current < 7)) && ((((opponents & (((1 << current) | 0))) | 0)) !== 0))) {
                    (run = ((run | ((1 << current) | 0)) | 0));
                    (current = ((current + dir) | 0));
                }
                if ((((current >= 0) && (current < 7)) && ((((own & (((1 << current) | 0))) | 0)) !== 0))) {
                    (captured = ((captured | run) | 0));
                }
            }
            (own = ((own | ((captured | (((1 << at) | 0))) | 0)) | 0));
        }
        (hash = Mix(Mix(hash, own), captured));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 8, 8]);
    let values: Int32Array = new Int32Array([3, 1, ((-1) | 0), ((-1) | 0), 0, ((-1) | 0), ((-1) | 0), 1, 2, 0, ((-1) | 0), 0, ((-1) | 0), 0, 1, 0, 0, 1, 5, 0, ((-1) | 0), 0, 0, 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490385;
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
