function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    let velocity: number = 0;
    let acceleration: number = 0;
    let position: number = 0;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let target: number = Math.min(Math.max(x[i], ((-20) | 0)), 20);
        let targetAcceleration: number = Math.min(Math.max(((target - velocity) | 0), ((-6) | 0)), 6);
        (acceleration = ((acceleration + Math.min(Math.max(((targetAcceleration - acceleration) | 0), ((-2) | 0)), 2)) | 0));
        let next: number = ((velocity + acceleration) | 0);
        if (((next < ((-20) | 0)) || (next > 20))) {
            (acceleration = 0);
        }
        (velocity = Math.min(Math.max(next, ((-20) | 0)), 20));
        (position = ((position + velocity) | 0));
        (hash = Mix(Mix(Mix(hash, position), velocity), acceleration));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 8, 6, 3]);
    let values: Int32Array = new Int32Array([20, 20, 20, 20, 20, 0, ((-20) | 0), ((-20) | 0), 0, ((-20) | 0), ((-20) | 0), ((-20) | 0), ((-20) | 0), 20, 1, ((-1) | 0), 0]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490653;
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
