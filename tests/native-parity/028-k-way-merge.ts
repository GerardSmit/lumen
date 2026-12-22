class RunMerger {
    private readonly next: Int32Array;
    private readonly heap: Int32Array;
    private readonly data: Int32Array;
    private readonly runLength: number;
    private size: number;

    constructor(data: Int32Array, runs: number, runLength: number) {
        this.data = data;
        this.runLength = runLength;
        this.next = new Int32Array(runs);
        this.heap = new Int32Array(runs);
        this.size = runs;
        for (let r = 0; r < runs; r++) {
            this.next[r] = r * runLength;
            this.heap[r] = r;
        }
        for (let slot = (runs >>> 1) - 1; slot >= 0; slot--) this.siftDown(slot);
    }

    get isEmpty(): boolean {
        return this.size === 0;
    }

    private key(slot: number): number {
        return this.data[this.next[this.heap[slot]]];
    }

    private siftDown(slot: number): void {
        for (;;) {
            let smallest = slot;
            const left = 2 * slot + 1;
            const right = left + 1;
            if (left < this.size && this.key(left) < this.key(smallest)) smallest = left;
            if (right < this.size && this.key(right) < this.key(smallest)) smallest = right;
            if (smallest === slot) return;
            const run = this.heap[slot];
            this.heap[slot] = this.heap[smallest];
            this.heap[smallest] = run;
            slot = smallest;
        }
    }

    pop(): number {
        const run = this.heap[0];
        const value = this.data[this.next[run]++];
        if (this.next[run] === (run + 1) * this.runLength) {
            this.heap[0] = this.heap[--this.size];
        }
        this.siftDown(0);
        return value;
    }
}

const runs = 64;
const runLength = 16384;
const total = runs * runLength;

function main(): void {
    const data = new Int32Array(total);
    let seed = 5381;
    for (let r = 0; r < runs; r++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        let value = seed >>> 12;
        for (let i = 0; i < runLength; i++) {
            seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
            value += (seed >>> 20) & 255;
            data[r * runLength + i] = value;
        }
    }
    const merger = new RunMerger(data, runs, runLength);
    const output = new Int32Array(total);
    let k = 0;
    while (!merger.isEmpty) output[k++] = merger.pop();
    let sorted = true;
    for (let i = 1; i < output.length; i++) {
        if (output[i - 1] > output[i]) sorted = false;
    }
    let checksum = 0;
    for (const value of output) checksum = (checksum * 131 + value) % 998244353;
    console.log(sorted ? "True" : "False");
    console.log(output[0]);
    console.log(output[total / 2]);
    console.log(output[total - 1]);
    console.log(checksum);
}

main();
