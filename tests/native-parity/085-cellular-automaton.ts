const Width: number = 8192;

const Generations: number = 800;

function RunRule(rule: number, generations: number, alive: { value: bigint }, hash: { value: number }): void {
    let cells: Uint8Array = new Uint8Array(Width);
    let next: Uint8Array = new Uint8Array(Width);
    (cells[((Width / 2) | 0)] = 1);
    (cells[((Width / 3) | 0)] = 1);
    for (let g: number = 0; (g < generations); (g = ((g + 1) | 0))) {
        for (let i: number = 0; (i < Width); (i = ((i + 1) | 0))) {
            let left: number = cells[(((((((i + Width) | 0) - 1) | 0)) % Width) | 0)];
            let right: number = cells[(((((i + 1) | 0)) % Width) | 0)];
            let pattern: number = (((((((left << 2) | 0)) | (((cells[i] << 1) | 0))) | 0) | right) | 0);
            (next[i] = (((((((rule >> pattern) | 0)) & 1) | 0)) & 255));
        }
        ([cells, next] = ([next, cells]).cloneValue());
    }
    (alive.value = BigInt(0));
    (hash.value = 2166136261);
    for (const cell of cells) {
        (alive.value = BigInt.asIntN(64, (alive.value + BigInt(cell))));
        (hash.value = (Math.imul((((hash.value ^ cell) >>> 0)), 16777619) >>> 0));
    }
}

function main(): void {
    let rules: Int32Array = new Int32Array([30, 90, 110]);
    for (const rule of rules) {
        let alive: bigint = 0n;
        let hash: number = 0;
        RunRule(rule, Generations, { get value(): bigint { return alive; }, set value(_reference1Value: bigint) { alive = _reference1Value; } }, { get value(): number { return hash; }, set value(_reference2Value: number) { hash = _reference2Value; } });
        console.log(String(alive));
        console.log(String(hash));
    }
    return;
}

main();
