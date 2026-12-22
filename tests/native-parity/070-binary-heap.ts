class MinHeap {
    items: BigInt64Array = new BigInt64Array(16);

    count: number = 0;

    get Count(): number { return this.count; }

    Push(value: bigint): void {
        if ((this.count === this.items.length)) {
            let grown: BigInt64Array = new BigInt64Array((Math.imul(this.items.length, 2) | 0));
            for (let k: number = 0; (k < this.count); (k = ((k + 1) | 0))) {
                (grown[k] = this.items[k]);
            }
            (this.items = grown);
        }
        let i: number = (this.count++);
        while ((i > 0)) {
            let parent: number = (((((i - 1) | 0)) / 2) | 0);
            if ((this.items[parent] <= value)) {
                break;
            }
            (this.items[i] = this.items[parent]);
            (i = parent);
        }
        (this.items[i] = value);
    }

    Pop(): bigint {
        let top: bigint = this.items[0];
        let last: bigint = this.items[(this.count = ((this.count - 1) | 0))];
        let n: number = this.count;
        let i: number = 0;
        while (true) {
            let child: number = (((Math.imul(2, i) | 0) + 1) | 0);
            if ((child >= n)) {
                break;
            }
            if (((((child + 1) | 0) < n) && (this.items[((child + 1) | 0)] < this.items[child]))) {
                (child = ((child + 1) | 0));
            }
            if ((this.items[child] >= last)) {
                break;
            }
            (this.items[i] = this.items[child]);
            (i = child);
        }
        if ((n > 0)) {
            (this.items[i] = last);
        }
        return top;
    }
}

const Initial: number = 1000;

const Events: number = 1500000;

function main(): void {
    let heap: MinHeap = new MinHeap();
    let seed: number = 2024;
    for (let i: number = 0; (i < Initial); (i = ((i + 1) | 0))) {
        (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
        heap.Push(BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, BigInt((((seed >>> 10) >>> 0)))) * BigInt(4096))) + BigInt(i))));
    }
    let clock: bigint = BigInt(0);
    let checksum: bigint = BigInt(0);
    let peak: number = heap.Count;
    for (let e: number = 0; (e < Events); (e = ((e + 1) | 0))) {
        let ev: bigint = heap.Pop();
        (clock = BigInt.asIntN(64, (ev / BigInt(4096))));
        (checksum = BigInt.asIntN(64, (checksum ^ BigInt.asIntN(64, (ev + BigInt(e))))));
        (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
        let spawn: number = (((((((seed >>> 16) >>> 0)) % 3) >>> 0)) | 0);
        for (let s: number = 0; (s < spawn); (s = ((s + 1) | 0))) {
            (seed = (((Math.imul(seed, 1103515245) >>> 0) + 12345) >>> 0));
            let delay: bigint = BigInt(((1 + (((seed >>> 20) >>> 0))) >>> 0));
            heap.Push(BigInt.asIntN(64, (BigInt.asIntN(64, ((BigInt.asIntN(64, (clock + delay))) * BigInt(4096))) + BigInt((BigInt((((((e + s) | 0)) & 4095) | 0)))))));
        }
        if ((heap.Count === 0)) {
            heap.Push(BigInt.asIntN(64, ((BigInt.asIntN(64, (clock + BigInt(1)))) * BigInt(4096))));
        }
        if ((heap.Count > peak)) {
            (peak = heap.Count);
        }
    }
    console.log(String(clock));
    console.log(String(checksum));
    console.log(String(heap.Count));
    console.log(String(peak));
    return;
}

main();
