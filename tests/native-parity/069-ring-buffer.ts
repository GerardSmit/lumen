class RingBuffer {
    items: Int32Array = null!;

    mask: number = 0;

    head: number = 0;

    count: number = 0;

    constructor(capacity: number) {
        (this.items = new Int32Array(capacity));
        (this.mask = ((capacity - 1) | 0));
    }

    get Count(): number { return this.count; }

    TryPush(value: number): boolean {
        if ((this.count === this.items.length)) {
            return false;
        }
        (this.items[(((((this.head + this.count) | 0)) & this.mask) | 0)] = value);
        (this.count = ((this.count + 1) | 0));
        return true;
    }

    Pop(): number {
        let value: number = this.items[this.head];
        (this.head = (((((this.head + 1) | 0)) & this.mask) | 0));
        (this.count = ((this.count - 1) | 0));
        return value;
    }
}

const Capacity: number = 4096;

const Steps: number = 8000000;

function main(): void {
    let ring: RingBuffer = new RingBuffer(Capacity);
    let seed: number = 7;
    let checksum: bigint = BigInt(0);
    let dropped: number = 0;
    let peak: number = 0;
    let produced: number = 0;
    for (let step: number = 0; (step < Steps); (step = ((step + 1) | 0))) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        let burst: number = (((((((seed >>> 28) >>> 0)) & 3) >>> 0)) | 0);
        for (let i: number = 0; (i < burst); (i = ((i + 1) | 0))) {
            if ((!ring.TryPush((produced++)))) {
                (dropped = ((dropped + 1) | 0));
            }
        }
        if ((ring.Count > peak)) {
            (peak = ring.Count);
        }
        let drain: number = (((((((seed >>> 24) >>> 0)) & 3) >>> 0)) | 0);
        for (let i: number = 0; ((i < drain) && (ring.Count > 0)); (i = ((i + 1) | 0))) {
            (checksum = BigInt.asIntN(64, (BigInt.asIntN(64, (checksum * BigInt(31))) + BigInt(ring.Pop()))));
        }
    }
    while ((ring.Count > 0)) {
        (checksum = BigInt.asIntN(64, (checksum + BigInt(ring.Pop()))));
    }
    console.log(String(checksum));
    console.log(String(dropped));
    console.log(String(peak));
    console.log(String(produced));
    return;
}

main();
