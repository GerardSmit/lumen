function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let length: number = b[0];
    for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
        let value: number = 0;
        for (const lane of a) {
            (value = (((((value << 1) | 0)) | ((((((lane >> i) | 0)) & 1) | 0))) | 0));
        }
        result.push(value);
    }
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([0, 0, 0, 0, 0]), new Int32Array([0, 0, 0, 0, 0])], [new Int32Array([0, 1, 1, 0, 0]), new Int32Array([1, 0, 0, 0, 0])], [new Int32Array([0, 15, 15, 15, 0]), new Int32Array([4, 0, 0, 0, 0])], [new Int32Array([248, 7, 7, 198, 192]), new Int32Array([8, 0, 0, 0, 0])], [new Int32Array([101, 3994, 1979, 3018, 3298]), new Int32Array([12, 0, 0, 0, 0])], [new Int32Array([253952, 8160, 138782, 104857, 87381]), new Int32Array([18, 0, 0, 0, 0])], [new Int32Array([33488896, 16842496, 15790320, 13421772, 11184810]), new Int32Array([25, 0, 0, 0, 0])], [new Int32Array([149, 362, 74, 331, 472]), new Int32Array([9, 0, 0, 0, 0])], [new Int32Array([1737, 63798, 45350, 47956, 32778]), new Int32Array([16, 0, 0, 0, 0])], [new Int32Array([8661318, 8115897, 2294664, 9019942, 5404370]), new Int32Array([24, 0, 0, 0, 0])], [new Int32Array([665788814, 1481694833, 1628441637, 1488586538, 1291130944]), new Int32Array([31, 0, 0, 0, 0])], [new Int32Array([1662601805, 484750754, 119963824, 2020776663, 207231963]), new Int32Array([31, 0, 0, 0, 0])], [new Int32Array([1082147336, 1065068007, 2051840081, 743816634, 924745276]), new Int32Array([31, 0, 0, 0, 0])], [new Int32Array([50542608, 1551386597, 1861604170, 2045043450, 1689579114]), new Int32Array([31, 0, 0, 0, 0])], [new Int32Array([1309278916, 838204699, 26276664, 1149880358, 272725093]), new Int32Array([31, 0, 0, 0, 0])]];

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
