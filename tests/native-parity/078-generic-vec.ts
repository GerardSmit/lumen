interface Point {
    x: number;
    y: number;
}

interface Order<T> {
    less(a: T, b: T): boolean;
}

class Vec<T> {
    private items = new Array<T>(4);
    count = 0;

    get capacity(): number { return this.items.length; }
    at(index: number): T { return this.items[index]; }

    add(item: T): void {
        if (this.count === this.items.length) {
            const grown = new Array<T>(this.items.length * 2);
            for (let i = 0; i < this.count; i++) grown[i] = this.items[i];
            this.items = grown;
        }
        this.items[this.count++] = item;
    }

    sort<TOrder extends Order<T>>(order: TOrder): void {
        for (let i = (this.count >>> 1) - 1; i >= 0; i--) this.siftDown(order, i, this.count);
        for (let end = this.count - 1; end > 0; end--) {
            const first = this.items[0];
            this.items[0] = this.items[end];
            this.items[end] = first;
            this.siftDown(order, 0, end);
        }
    }

    private siftDown(order: Order<T>, i: number, size: number): void {
        const value = this.items[i];
        for (;;) {
            let child = 2 * i + 1;
            if (child >= size) break;
            if (child + 1 < size && order.less(this.items[child], this.items[child + 1])) child++;
            if (!order.less(value, this.items[child])) break;
            this.items[i] = this.items[child];
            i = child;
        }
        this.items[i] = value;
    }
}

function main(): void {
    const points = new Vec<Point>();
    let seed = 271828;
    for (let i = 0; i < 250000; i++) {
        seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
        points.add({ x: seed >>> 22, y: (seed >>> 6) & 1023 });
    }
    points.sort({ less: (a, b) => a.x < b.x || (a.x === b.x && a.y < b.y) });

    const distances = new Vec<number>();
    let unique = 0;
    for (let i = 0; i < points.count; i++) {
        const p = points.at(i);
        if (i > 0 && p.x === points.at(i - 1).x && p.y === points.at(i - 1).y) continue;
        unique++;
        const dx = p.x - 512;
        const dy = p.y - 512;
        distances.add(dx * dx + dy * dy);
    }
    distances.sort({ less: (a, b) => a > b });

    let checksum = 0;
    for (let i = 0; i < points.count; i += 97) checksum += points.at(i).x * 1024 + points.at(i).y;
    let top = 0;
    for (let i = 0; i < 1000; i++) top += distances.at(i);
    console.log(unique);
    console.log(checksum);
    console.log(distances.at(0));
    console.log(distances.at(distances.count - 1));
    console.log(top);
    console.log(points.capacity);
}

main();
