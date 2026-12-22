function count<T>(source: Iterable<T>, test: (value: T) => boolean = () => true): number { let n = 0; for (const item of source) if (test(item)) n++; return n; }

function* where<T>(source: Iterable<T>, test: (item: T, i: number) => boolean): Iterable<T> { let i = 0; for (const item of source) if (test(item, i++)) yield item; }

const N: number = 1000000;

const Reps: number = 250;

function main(): void {
    let list: (number)[] = [];
    let state: number = 4242;
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1664525) >>> 0) + 1013904223) >>> 0));
        list.push(((((((state >>> 8) >>> 0)) | 0) % 1000000) | 0));
    }
    let total: bigint = BigInt(0);
    let above: bigint = BigInt(0);
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        let factor: number = ((((rep % 3) | 0) + 1) | 0);
        for (const x of list) {
            (total = BigInt.asIntN(64, (total + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(x)) * BigInt(factor))))));
        }
        let threshold: number = (Math.imul(rep, 9000) | 0);
        (above = BigInt.asIntN(64, (above + BigInt(count(where(list, (x: number) => ((x > threshold))))))));
    }
    console.log(String(list.length));
    console.log(String(total));
    console.log(String(above));
    return;
}

main();
