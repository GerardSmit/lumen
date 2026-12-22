function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 1) | 0) < n); (i = ((i + 2) | 0))) {
        let limit: number = ((((Math.imul((Math.abs(x[i]) | 0), (Math.abs(x[((i + 1) | 0)]) | 0)) | 0)) % 1000) | 0);
        let agreementFree: number = (Math.min(9, limit) | 0);
        if ((limit >= 100)) {
            (agreementFree = ((agreementFree + 81) | 0));
        }
        if ((limit >= 10)) {
            let place: number = ((limit < 100) ? 10 : 100);
            let previous: number = ((-1) | 0);
            let possible: number = 1;
            for (; (place > 0); (place = ((place / 10) | 0))) {
                let digit: number = ((((limit / place) | 0) % 10) | 0);
                let first: number = ((previous === ((-1) | 0)) ? 1 : 0);
                let suffix: number = ((place === 100) ? 81 : ((place === 10) ? 9 : 1));
                for (let choice: number = first; (choice < digit); (choice = ((choice + 1) | 0))) {
                    if ((choice !== previous)) {
                        (agreementFree = ((agreementFree + suffix) | 0));
                    }
                }
                if ((digit === previous)) {
                    (possible = 0);
                    break;
                }
                (previous = digit);
            }
            (agreementFree = ((agreementFree + possible) | 0));
        }
        (hash = Mix(hash, ((limit - agreementFree) | 0)));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 2, 2, 2, 2, 2]);
    let values: Int32Array = new Int32Array([1, 10, 1, 11, 10, 10, 30, 11, 9, 9]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839489739;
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
