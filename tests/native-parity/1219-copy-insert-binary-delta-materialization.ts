function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    if ((n < 5)) {
        return hash;
    }
    let output: Int32Array = new Int32Array(240);
    let written: number = 0;
    let errors: number = 0;
    for (let i: number = 5; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let op: number = ((x[i] & 3) | 0);
        let width: number = ((1 + ((((Math.abs(x[((i + 2) | 0)]) | 0) % 5) | 0))) | 0);
        let source: number = (((Math.abs(x[((i + 1) | 0)]) | 0) % 5) | 0);
        if ((op === 0)) {
            if ((((source + width) | 0) > 5)) {
                (errors = ((errors + 1) | 0));
                continue;
            }
            output.subarray(written, (written + width)).set(x.subarray(source, (source + width)));
            (written = ((written + width) | 0));
        }
        else {
            if ((op === 1)) {
                for (let j: number = 0; (j < width); (j = ((j + 1) | 0))) {
                    (output[(written++)] = x[((i + 1) | 0)]);
                }
            }
            else {
                if (((op === 2) && (width <= written))) {
                    (written = ((written - width) | 0));
                }
                else {
                    if ((op === 2)) {
                        (errors = ((errors + 1) | 0));
                    }
                }
            }
        }
    }
    (hash = Mix(Mix(hash, written), errors));
    for (let i: number = 0; (i < written); (i = ((i + 1) | 0))) {
        (hash = Mix(hash, output[i]));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 1, 5, 14, 14]);
    let values: Int32Array = new Int32Array([0, 1, 2, 3, 4, 5, 1, 2, 3, 4, 5, 0, 2, 2, 1, ((-7) | 0), 4, 2, 0, 2, 1, 2, 3, 4, 5, 0, 3, 4, 2, 0, 4, 0, 1, 1]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490354;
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
