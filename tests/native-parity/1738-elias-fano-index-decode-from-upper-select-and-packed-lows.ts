function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let upper: number = ((((a[0] | (((a[1] << 16) | 0))) | 0)) >>> 0);
    let index: number = 0;
    for (let bit: number = 0; (bit < 31); (bit = ((bit + 1) | 0))) {
        if ((((((((upper >>> bit) >>> 0)) & 1) >>> 0)) === 0)) {
            continue;
        }
        let lower: number = (((((a[((3 + ((index / 8) | 0)) | 0)] >> ((Math.imul(2, (((index % 8) | 0))) | 0))) | 0)) & 3) | 0);
        result.push((((Math.imul((((bit - index) | 0)), 4) | 0) + lower) | 0));
        (index = ((index + 1) | 0));
    }
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([0, 0, 0, 0, 0, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([8, 0, 1, 0, 0, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([8, 0, 1, 2, 0, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([216, 0, 4, 200, 0, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([14068, 0, 9, 13203, 1, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([63421, 94, 18, 37779, 37779, 3, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([48623, 24311, 25, 58596, 58596, 58596, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([1900, 0, 7, 9452, 0, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([7660, 0, 9, 20040, 2, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([31708, 1, 12, 14628, 57, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([63420, 2, 13, 58596, 228, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([61306, 5, 14, 37779, 915, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([61306, 2, 13, 37779, 211, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([61306, 5, 14, 37779, 915, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])], [new Int32Array([61306, 5, 14, 37779, 915, 0, 0]), new Int32Array([0, 0, 0, 0, 0, 0, 0])]];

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
