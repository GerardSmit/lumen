function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let length: number = b[0];
    if ((length === 0)) {
        result.push(((-1) | 0));
        return result;
    }
    for (let start: number = 0; (start < length); ) {
        let end: number = ((start + a[start]) | 0);
        if ((((end <= start) || (end > length)) || a.subarray(((start + 1) | 0), (((start + 1) | 0) + ((((end - start) | 0) - 1) | 0))).includes(0))) {
            result.push(((-1) | 0));
            break;
        }
        result.push(...Array.from(a.subarray(((start + 1) | 0), (((start + 1) | 0) + ((((end - start) | 0) - 1) | 0))).slice()));
        if ((end < length)) {
            result.push(0);
        }
        (start = end);
    }
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([1]), new Int32Array([1])], [new Int32Array([1, 1]), new Int32Array([2, 0])], [new Int32Array([5, 15, 15, 15, 15]), new Int32Array([5, 0, 0, 0, 0])], [new Int32Array([1, 8, 15, 15, 17, 17, 17, 20, 20]), new Int32Array([9, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([5, 21, 16, 17, 15, 8, 22, 20, 16, 15, 15, 14, 12]), new Int32Array([13, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([10, 4, 5, 6, 7, 8, 9, 10, 11, 12, 9, 14, 15, 16, 17, 18, 19, 20, 21]), new Int32Array([19, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([13, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 8, 14, 15, 16, 17, 18, 19, 0]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([10, 19, 15, 17, 16, 18, 9, 16, 18, 12]), new Int32Array([10, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([6, 17, 14, 15, 18, 11, 11, 19, 17, 15, 19, 17, 11, 15, 15, 9, 16]), new Int32Array([17, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([4, 9, 20, 19, 17, 10, 11, 18, 14, 21, 16, 10, 17, 10, 20, 10, 11, 15, 14, 17, 11]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([1, 20, 19, 21, 19, 9, 15, 10, 17, 19, 11, 15, 14, 10, 17, 9, 9, 18, 19, 18, 19]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([6, 20, 12, 19, 18, 8, 13, 20, 16, 10, 20, 9, 20, 12, 9, 17, 15, 17, 8, 2, 18]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([1, 6, 11, 10, 20, 8, 12, 14, 11, 11, 18, 12, 8, 8, 12, 18, 15, 11, 10, 8, 14]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([9, 9, 8, 9, 8, 19, 12, 16, 11, 12, 16, 10, 18, 21, 20, 16, 8, 21, 17, 8, 9]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([4, 10, 11, 20, 1, 4, 8, 18, 17, 12, 21, 10, 11, 14, 14, 16, 15, 12, 17, 9, 19]), new Int32Array([21, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])]];

function main(): void {
    let hash: number = 2166136261;
    for (const [a, b] of Fixtures) {
        let result: (number)[] = Run(a, b);
        (hash = (Math.imul((((hash ^ (result.length >>> 0)) >>> 0)), 16777619) >>> 0));
        for (const value of result) {
            (hash = (Math.imul((((hash ^ (value >>> 0)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(hash));
    return;
}

main();
