function buildFailure(pattern: Uint8Array): Int32Array {
    const failure = new Int32Array(pattern.length);
    let k = 0;
    for (let i = 1; i < pattern.length; i++) {
        while (k > 0 && pattern[i] !== pattern[k]) k = failure[k - 1];
        if (pattern[i] === pattern[k]) k++;
        failure[i] = k;
    }
    return failure;
}

function countMatches(text: Uint8Array, pattern: Uint8Array, failure: Int32Array): [number, number] {
    let count = 0;
    let positions = 0;
    let k = 0;
    for (let i = 0; i < text.length; i++) {
        while (k > 0 && text[i] !== pattern[k]) k = failure[k - 1];
        if (text[i] === pattern[k]) k++;
        if (k === pattern.length) {
            count++;
            positions += i - pattern.length + 1;
            k = failure[k - 1];
        }
    }
    return [count, positions];
}

function main(): void {
    const text = new Uint8Array(4 * 1024 * 1024);
    let seed = 88172645;
    for (let i = 0; i < text.length; i++) {
        seed ^= seed << 13;
        seed ^= seed >>> 17;
        seed ^= seed << 5;
        const r = seed & 15;
        text[i] = r < 9 ? 97 : r < 14 ? 98 : 99;
    }
    const lengths = [6, 11, 18, 30];
    const starts = [1000, 777777, 2000000, 4000000];
    let positionSum = 0;
    for (let p = 0; p < lengths.length; p++) {
        const pattern = new Uint8Array(lengths[p]);
        for (let i = 0; i < pattern.length; i++) pattern[i] = text[starts[p] + i];
        const [count, positions] = countMatches(text, pattern, buildFailure(pattern));
        console.log(count);
        positionSum += positions;
    }
    console.log(positionSum);
}

main();
