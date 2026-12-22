function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let count: number = b[0];
    let position: number = 0;
    for (let i: number = 0; (i < count); (i = ((i + 1) | 0))) {
        let width: number = ((2 + (((((b[((i + 1) | 0)] + 12) | 0)) % 4) | 0)) | 0);
        let word: number = 0;
        for (let j: number = 0; (j < width); (j = ((j + 1) | 0)), (position = ((position + 1) | 0))) {
            (word = ((word | ((((((((a[((position / 8) | 0)] >> (((position % 8) | 0))) | 0)) & 1) | 0)) << j) | 0)) | 0));
        }
        let sign: number = ((1 << (((width - 1) | 0))) | 0);
        result.push((((((word ^ sign) | 0)) - sign) | 0));
    }
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([0]), new Int32Array([0])], [new Int32Array([0, 0]), new Int32Array([1, 0])], [new Int32Array([138, 2, 0, 0, 0]), new Int32Array([4, 0, 2, 4, 0])], [new Int32Array([32, 130, 16, 126, 0, 0, 0, 0, 0]), new Int32Array([8, 2, 2, 3, 3, 3, 5, 5, 8])], [new Int32Array([24, 129, 60, 3, 0, 0, 0, 0, 0]), new Int32Array([8, 9, 0, 8, 7, 1, 2, ((-1) | 0), ((-1) | 0)])], [new Int32Array([227, 212, 188, 13, 0, 0, 0, 0, 0]), new Int32Array([8, 8, 7, 6, 5, 4, 3, 2, 1])], [new Int32Array([212, 46, 209, 13, 0, 0, 0, 0, 0]), new Int32Array([8, ((-12) | 0), ((-11) | 0), ((-10) | 0), ((-9) | 0), ((-8) | 0), ((-7) | 0), ((-6) | 0), ((-5) | 0)])], [new Int32Array([138, 17, 63, 0, 0, 0, 0, 0, 0]), new Int32Array([8, 0, 5, 4, 7, ((-4) | 0), 7, 4, 0])], [new Int32Array([36, 40, 99, 8, 0, 0, 0, 0, 0]), new Int32Array([8, 7, 3, ((-3) | 0), ((-4) | 0), 1, 0, 3, 5])], [new Int32Array([124, 12, 221, 37, 0, 0, 0, 0, 0]), new Int32Array([8, ((-2) | 0), 7, 7, 0, 7, ((-3) | 0), ((-1) | 0), 4])], [new Int32Array([48, 134, 52, 1, 0, 0, 0, 0, 0]), new Int32Array([8, ((-3) | 0), 5, ((-4) | 0), 2, ((-4) | 0), 2, 2, ((-5) | 0)])], [new Int32Array([255, 110, 195, 3, 0, 0, 0, 0, 0]), new Int32Array([8, ((-3) | 0), 7, ((-3) | 0), ((-4) | 0), ((-5) | 0), 6, 8, 3])], [new Int32Array([240, 254, 3, 7, 0, 0, 0, 0, 0]), new Int32Array([8, ((-3) | 0), 2, 1, ((-4) | 0), ((-4) | 0), 6, 3, 6])], [new Int32Array([28, 219, 252, 24, 0, 0, 0, 0, 0]), new Int32Array([8, ((-3) | 0), 1, 4, ((-5) | 0), ((-5) | 0), 6, 2, 5])], [new Int32Array([237, 7, 28, 0, 0, 0, 0, 0, 0]), new Int32Array([8, 2, 7, ((-4) | 0), ((-4) | 0), ((-5) | 0), ((-4) | 0), 4, 0])]];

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
