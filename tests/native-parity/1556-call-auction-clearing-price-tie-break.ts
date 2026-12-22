function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let block: number = 0; (block < n); (block = ((block + 12) | 0))) {
        let end: number = (Math.min(((block + 12) | 0), n) | 0);
        let bestPrice: number = 0;
        let bestVolume: number = ((-1) | 0);
        let bestGap: number = 0;
        for (let price: number = 0; (price < 8); (price = ((price + 1) | 0))) {
            let sellers: number = 0;
            let buyers: number = 0;
            for (let i: number = block; (((i + 1) | 0) < end); (i = ((i + 2) | 0))) {
                let amount: number = x[i];
                let limit: number = ((x[((i + 1) | 0)] & 7) | 0);
                if (((amount > 0) && (limit >= price))) {
                    (buyers = ((buyers + amount) | 0));
                }
                else {
                    if (((amount < 0) && (limit <= price))) {
                        (sellers = ((sellers - amount) | 0));
                    }
                }
            }
            let volume: number = (Math.min(buyers, sellers) | 0);
            let gap: number = (Math.abs(((buyers - sellers) | 0)) | 0);
            if (((volume > bestVolume) || (((volume === bestVolume) && (gap < bestGap))))) {
                (bestPrice = price);
                (bestVolume = volume);
                (bestGap = gap);
            }
        }
        (hash = Mix(Mix(Mix(hash, bestPrice), bestVolume), bestGap));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 4, 8, 4, 6]);
    let values: Int32Array = new Int32Array([0, 5, 7, ((-5) | 0), 1, 9, 4, ((-10) | 0), 3, ((-2) | 0), 4, 3, 7, 6, 0, ((-6) | 0), 7, 3, 4, 2, 7, ((-4) | 0), 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839491045;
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
