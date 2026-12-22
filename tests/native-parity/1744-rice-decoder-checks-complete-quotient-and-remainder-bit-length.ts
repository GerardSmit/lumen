function Run(a: Int32Array, b: Int32Array): (number)[] {
    let result: (number)[] = [];
    let parameter: number = 0;
    let length: number = 0;
    ([parameter, length] = ([b[0], b[1]]).cloneValue());
    function Read(index: number): number {
        return (((((a[((index / 8) | 0)] >> (((7 - ((index % 8) | 0)) | 0))) | 0)) & 1) | 0);
    }
    for (let i: number = 0; (i < length); ) {
        let quotient: number = 0;
        while (((i < length) && (Read(i) !== 0))) {
            (quotient = ((quotient + 1) | 0));
            (i = ((i + 1) | 0));
        }
        if ((((i + parameter) | 0) >= length)) {
            result.push(((-1) | 0));
            break;
        }
        (i = ((i + 1) | 0));
        let value: number = quotient;
        for (let j: number = 0; (j < parameter); (j = ((j + 1) | 0))) {
            (value = (((Math.imul(value, 2) | 0) + Read((i++))) | 0));
        }
        result.push(value);
    }
    return result;
}

const Fixtures: ([Int32Array, Int32Array])[] = [[new Int32Array([0, 0]), new Int32Array([1, 0])], [new Int32Array([252, 0]), new Int32Array([1, 8])], [new Int32Array([254, 127, 63, 159, 192]), new Int32Array([1, 36, 0, 0, 0])], [new Int32Array([165, 173, 134, 24, 103, 152]), new Int32Array([3, 45, 0, 0, 0, 0])], [new Int32Array([255, 207, 239, 249, 252, 252, 255, 223, 251, 253]), new Int32Array([1, 80, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([52, 86, 120, 70, 64]), new Int32Array([3, 35, 0, 0, 0])], [new Int32Array([25, 115, 121, 192]), new Int32Array([1, 27, 0, 0])], [new Int32Array([255, 159, 207, 243, 251, 254, 249, 253, 255, 64]), new Int32Array([1, 74, 0, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([241, 207, 94, 117, 199, 175, 0]), new Int32Array([2, 51, 0, 0, 0, 0, 0])], [new Int32Array([199, 191, 92, 103, 94, 120]), new Int32Array([2, 47, 0, 0, 0, 0])], [new Int32Array([252, 255, 159, 249, 255, 60, 254, 123, 254]), new Int32Array([1, 72, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([255, 191, 127, 231, 251, 223, 207, 251, 252]), new Int32Array([1, 71, 0, 0, 0, 0, 0, 0, 0])], [new Int32Array([252, 249, 239, 253, 239, 223, 207, 128]), new Int32Array([1, 58, 0, 0, 0, 0, 0, 0])], [new Int32Array([243, 190, 119, 254, 125, 254, 252]), new Int32Array([1, 55, 0, 0, 0, 0, 0])], [new Int32Array([140, 179, 165, 31, 28, 0]), new Int32Array([3, 42, 0, 0, 0, 0])]];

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
