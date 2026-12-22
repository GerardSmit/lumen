function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    if ((b.length !== 0)) {
        let low: number = 0;
        let high: number = ((1 << ((((Math.imul(2, b.length) | 0) + 1) | 0))) | 0);
        let code: number = a[0];
        for (const model of b) {
            let cut: number = ((low + (((Math.imul((((high - low) | 0)), model) | 0) / 4) | 0)) | 0);
            let upper: boolean = (code >= cut);
            result.push((upper ? 1 : 0));
            if (upper) {
                (low = cut);
            }
            else {
                (high = cut);
            }
        }
    }
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([]), new Int32Array([])], [new Int32Array([5]), new Int32Array([1])], [new Int32Array([494, 0, 0, 0]), new Int32Array([1, 3, 2, 1])], [new Int32Array([131045, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([3, 3, 1, 1, 1, 3, 3, 3])], [new Int32Array([131036, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 1, 3, 2, 2, 3, 3, 3])], [new Int32Array([216, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([3, 2, 1, 3, 2, 1, 3, 2])], [new Int32Array([72, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 2, 3, 1, 2, 3, 1, 2])], [new Int32Array([130160, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 3, 2, 2, 3, 2, 2, 1])], [new Int32Array([126140, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([2, 1, 1, 3, 2, 1, 1, 3])], [new Int32Array([54688, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([2, 2, 2, 1, 2, 1, 3, 2])], [new Int32Array([130562, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 3, 3, 3, 3, 3, 3, 2])], [new Int32Array([76988, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 2, 1, 3, 2, 1, 3, 1])], [new Int32Array([61010, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 3, 2, 3, 3, 1, 1, 1])], [new Int32Array([2480, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([1, 2, 2, 2, 2, 1, 3, 3])], [new Int32Array([48552, 0, 0, 0, 0, 0, 0, 0]), new Int32Array([3, 2, 3, 3, 2, 3, 2, 1])]];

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
