const size = 1000000;
const repetitions = 200;

function main(): void {
    const data = new Int32Array(size);
    let state = 2024;
    for (let i = 0; i < size; i++) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        data[i] = (state >>> 12) % 100000;
    }

    let counted = 0;
    let anyHits = 0;
    let allHits = 0;
    let lastAny = false;
    let lastAll = false;
    for (let rep = 0; rep < repetitions; rep++) {
        const m = rep % 7;
        counted += data.reduce((count, x) => count + (x % 7 === m ? 1 : 0), 0);
        const target = 100000 - rep * 3;
        lastAny = data.some(x => x === target);
        if (lastAny) anyHits++;
        const limit = 99980 + rep % 25;
        lastAll = data.every(x => x < limit);
        if (lastAll) allHits++;
    }
    console.log(counted);
    console.log(anyHits);
    console.log(allHits);
    console.log(lastAny ? "True" : "False");
    console.log(lastAll ? "True" : "False");
}

main();
