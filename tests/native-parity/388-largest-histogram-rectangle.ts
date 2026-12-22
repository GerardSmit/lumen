import * as _dotnetCollections from "./support/collections.ts";

function Run(data: Int32Array): bigint {
    let stack: (number)[] = [];
    let best: number = 0;
    for (let i: number = 0; (i <= data.length); (i = ((i + 1) | 0))) {
        let height: number = ((i < data.length) ? data[i] : 0);
        let top: number = 0;
        while ((_dotnetCollections.tryTake(stack, { get value(): number { return top; }, set value(_reference1Value: number) { top = _reference1Value; } }, 0, false, false) && (data[top] > height))) {
            stack.pop()!;
            let previous: number = 0;
            let left: number = (_dotnetCollections.tryTake(stack, { get value(): number { return previous; }, set value(_reference2Value: number) { previous = _reference2Value; } }, 0, false, false) ? ((previous + 1) | 0) : 0);
            (best = (Math.max(best, (Math.imul(data[top], (((i - left) | 0))) | 0)) | 0));
        }
        stack.push(i);
    }
    return BigInt(best);
}

function main(): void {
    let data: Int32Array = new Int32Array(1024);
    let state: number = 278972;
    for (let i: number = 0; (i < data.length); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        (data[i] = ((((state >>> 24) >>> 0)) | 0));
    }
    let checksum: bigint = BigInt(0);
    for (let rep: number = 0; (rep < 16); (rep = ((rep + 1) | 0))) {
        (data[(Math.imul(rep, 3) | 0)] = ((data[(Math.imul(rep, 3) | 0)] ^ ((rep + 1) | 0)) | 0));
        (data[data.length - 33] = 0);
        data.subarray(((data.length - 32) | 0)).fill(((28 + (Math.imul(6, rep) | 0)) | 0));
        (checksum = BigInt.asIntN(64, (checksum + Run(data))));
    }
    console.log(String(checksum));
    return;
}

main();
