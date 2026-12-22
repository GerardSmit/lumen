let state = 7;

function next(): number {
    state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
    return state >>> 8;
}

function editDistance(a: Uint8Array, b: Uint8Array, length: number, row: Int32Array): number {
    for (let j = 0; j <= length; j++) row[j] = j;
    for (let i = 1; i <= a.length; i++) {
        let diagonal = row[0];
        row[0] = i;
        for (let j = 1; j <= length; j++) {
            const above = row[j];
            const cost = a[i - 1] === b[j - 1] ? 0 : 1;
            row[j] = Math.min(Math.min(above + 1, row[j - 1] + 1), diagonal + cost);
            diagonal = above;
        }
    }
    return row[length];
}

function mutate(source: Uint8Array, destination: Uint8Array, rate: number): number {
    let length = 0;
    for (let i = 0; i < source.length && length < destination.length; i++) {
        const r = next() % 100;
        if (r < rate) {
            destination[length++] = 97 + next() % 4;
        } else if (r >= 2 * rate) {
            destination[length++] = source[i];
            if (r < 3 * rate && length < destination.length) {
                destination[length++] = 97 + next() % 4;
            }
        }
    }
    return length;
}

function main(): void {
    const n = 2000;
    const a = new Uint8Array(n);
    const b = new Uint8Array(2 * n);
    const row = new Int32Array(2 * n + 1);
    for (let i = 0; i < n; i++) a[i] = 97 + next() % 4;
    let total = 0;
    for (let rate = 2; rate <= 30; rate += 7) {
        const length = mutate(a, b, rate);
        const distance = editDistance(a, b, length, row);
        console.log(length);
        console.log(distance);
        total += distance;
    }
    console.log(total);
}

main();
