function isLetter(c: number): boolean {
    return (c >= 97 && c <= 122) || (c >= 65 && c <= 90);
}

function next(seed: number): number {
    return (Math.imul(seed, 1664525) + 1013904223) >>> 0;
}

function main(): void {
    const size = 8 * 1024 * 1024;
    const text = new Uint8Array(size);
    const separators = new Uint8Array([32, 32, 32, 32, 32, 10, 44, 46, 9, 45]);
    let seed = 1;
    let pos = 0;
    while (pos < size) {
        seed = next(seed);
        const length = 1 + (seed >>> 8) % 12;
        const capital = (seed >>> 24) % 8 === 0;
        for (let i = 0; i < length && pos < size; i++) {
            seed = next(seed);
            const letter = 97 + (seed >>> 16) % 26;
            text[pos++] = i === 0 && capital ? letter - 32 : letter;
        }
        seed = next(seed);
        const gap = 1 + (seed >>> 28) % 2;
        for (let i = 0; i < gap && pos < size; i++) {
            text[pos++] = separators[(seed >>> (8 + 4 * i)) % 10];
        }
    }
    let lines = 0;
    let words = 0;
    let capitalized = 0;
    let longest = 0;
    let current = 0;
    const letters = new Int32Array(26);
    for (const c of text) {
        if (isLetter(c)) {
            if (current === 0) {
                words++;
                if (c <= 90) capitalized++;
            }
            current++;
            letters[(c | 0x20) - 97]++;
        } else {
            longest = Math.max(longest, current);
            current = 0;
            if (c === 10) lines++;
        }
    }
    longest = Math.max(longest, current);
    let common = 0;
    for (let i = 1; i < letters.length; i++) {
        if (letters[i] > letters[common]) common = i;
    }
    console.log(lines);
    console.log(words);
    console.log(capitalized);
    console.log(longest);
    console.log(common);
    console.log(letters[common]);
}

main();
