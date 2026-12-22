function fromCodeUnits(units: Uint16Array, start = 0, count = units.length): string {
    let text = "";
    for (let i = start; i < start + count; i++) text += String.fromCharCode(units[i]);
    return text;
}

function* orderBy<T, K>(source: Iterable<T>, key: (item: T) => K): Iterable<T> {
    const entries = Array.from(source, item => ({ item, key: key(item) }));
    entries.sort((a, b) => a.key < b.key ? -1 : a.key > b.key ? 1 : 0);
    for (const entry of entries) yield entry.item;
}

const N: number = 20000;

const Reps: number = 12;

function main(): void {
    let words: (string)[] = new Array<string>(N).fill("");
    let state: number = 1987;
    let letters: Uint16Array = new Uint16Array(12);
    for (let i: number = 0; (i < N); (i = ((i + 1) | 0))) {
        (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
        let length: number = ((4 + (((((((state >>> 16) >>> 0)) % 8) >>> 0)) | 0)) | 0);
        for (let j: number = 0; (j < length); (j = ((j + 1) | 0))) {
            (state = (((Math.imul(state, 1103515245) >>> 0) + 12345) >>> 0));
            (letters[j] = ((((97 + (((((state >>> 16) >>> 0)) % 26) >>> 0)) >>> 0)) & 65535));
        }
        (words[i] = fromCodeUnits(letters, 0, length));
    }
    let checksum: bigint = BigInt(0);
    let first: string = "";
    for (let rep: number = 0; (rep < Reps); (rep = ((rep + 1) | 0))) {
        let sorted: (string)[] = Array.from(orderBy(words, (w: string) => (w)));
        for (let i: number = 0; (i < sorted.length); (i = ((i + 1) | 0))) {
            (checksum = BigInt.asIntN(64, (checksum + BigInt((((Math.imul(sorted[i].charCodeAt(0), (((i % 13) | 0))) | 0) + (Math.imul(sorted[i].length, rep) | 0)) | 0)))));
        }
        (first = sorted[rep]);
        let k: number = ((((Math.imul(rep, 7919) | 0)) % N) | 0);
        (words[k] = sorted[((((N - 1) | 0) - rep) | 0)]);
    }
    console.log(String(checksum));
    console.log(first);
    return;
}

main();
