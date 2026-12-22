import * as calendar from "./support/calendar.ts";

function Mix(hash: number, value: number): number {
    return (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0);
}

function Run(x: Int32Array): number {
    let n: number = x.length;
    let hash: number = 2166136261;
    for (let i: number = 0; (i < n); (i = ((i + 1) | 0))) {
        let serial: number = ((x[i] + 63) | 0);
        let month: number = 0;
        let day: number = 0;
        let phantom: number = ((serial === 60) ? 1 : 0);
        if ((phantom !== 0)) {
            (month = 2);
            (day = 29);
        }
        else {
            if (((serial > 0) && (serial <= 127))) {
                let ordinal: number = ((serial > 60) ? ((serial - 1) | 0) : serial);
                let civil: bigint = calendar.addDays(calendar.date(1899, 12, 31), ordinal);
                (month = calendar.month(civil));
                (day = calendar.day(civil));
            }
        }
        (hash = Mix(Mix(Mix(hash, month), day), phantom));
    }
    return hash;
}

function main(): void {
    let lengths: Int32Array = new Int32Array([0, 13, 5]);
    let values: Int32Array = new Int32Array([((-64) | 0), ((-63) | 0), ((-62) | 0), ((-33) | 0), ((-32) | 0), ((-31) | 0), ((-5) | 0), ((-4) | 0), ((-3) | 0), ((-2) | 0), ((-1) | 0), 0, 64, 64, 32, ((-3) | 0), 20, 4]);
    let checksum: number = 2166136261;
    let offset: number = 0;
    for (const length of lengths) {
        (checksum = Mix(checksum, (Run(values.subarray(offset, (offset + length))) | 0)));
        (offset = ((offset + length) | 0));
    }
    let state: number = 1839490377;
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
