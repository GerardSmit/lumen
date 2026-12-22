const size = 1000000;
const repetitions = 200;

function* whereSelect(
    source: Int32Array,
    predicate: (value: number) => boolean,
    project: (value: number) => number,
): Generator<number> {
    for (const value of source) {
        if (predicate(value)) yield project(value);
    }
}

function sum(values: Iterable<number>): number {
    let total = 0;
    for (const value of values) total += value;
    return total;
}

function main(): void {
    const data = new Int32Array(size);
    let state = 12345;
    for (let i = 0; i < size; i++) {
        state = (Math.imul(state, 1103515245) + 12345) >>> 0;
        data[i] = (state >>> 16) % 1000;
    }

    let total = 0;
    let kept = 0;
    for (let rep = 0; rep < repetitions; rep++) {
        const m = rep % 3;
        total += sum(whereSelect(data, x => x % 3 !== m, x => x * 2 + rep));
        kept += sum(whereSelect(data, x => x > rep * 4, x => x - rep * 4));
    }
    console.log(total);
    console.log(kept);
}

main();
