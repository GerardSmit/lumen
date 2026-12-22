function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (((i + 2) | 0) < n); (i = ((i + 3) | 0))) {
        let hue: number = (((((((x[i] % 24) | 0) + 24) | 0)) % 24) | 0);
        let saturation: number = (((Math.abs(x[((i + 1) | 0)]) | 0) & 7) | 0);
        let value: number = (Math.abs(x[((i + 2) | 0)]) | 0);
        let minimum: number = (((Math.imul(value, (((8 - saturation) | 0))) | 0) / 8) | 0);
        let fraction: number = ((hue & 3) | 0);
        let rising: number = ((minimum + (((Math.imul((((value - minimum) | 0)), fraction) | 0) / 4) | 0)) | 0);
        let falling: number = ((value - (((Math.imul((((value - minimum) | 0)), fraction) | 0) / 4) | 0)) | 0);
        let sector: number = ((hue / 4) | 0);
        let red: number = 0;
        let green: number = 0;
        let blue: number = 0;
        switch (sector) {
            case 0:
            {
                (red = value);
                (green = rising);
                (blue = minimum);
                break;
            }
            case 1:
            {
                (red = falling);
                (green = value);
                (blue = minimum);
                break;
            }
            case 2:
            {
                (red = minimum);
                (green = value);
                (blue = rising);
                break;
            }
            case 3:
            {
                (red = minimum);
                (green = falling);
                (blue = value);
                break;
            }
            case 4:
            {
                (red = rising);
                (green = minimum);
                (blue = value);
                break;
            }
            default:
            {
                (red = value);
                (green = minimum);
                (blue = falling);
                break;
            }
        }
        (hash = Mix(Mix(Mix(hash, red), green), blue));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 3, 3, 3, 3, 3, 3, 3]);
    let values: Int32Array = new Int32Array([0, 0, 64, ((-1) | 0), 7, 64, 20, 5, 19, 4, 7, 48, 9, 4, 31, 15, 5, 32, 17, 7, 40]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490649;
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
