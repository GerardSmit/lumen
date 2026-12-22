import { randomBytes } from "./support/inputs.ts";

type Change<T> = { action: 0 | 1 | 2; oldItem?: T; newItem?: T };

class ObservableList<T> {
    private readonly items: T[] = [];
    private readonly listeners: ((change: Change<T>) => void)[] = [];

    get length(): number { return this.items.length; }
    subscribe(listener: (change: Change<T>) => void): void { this.listeners.push(listener); }

    add(item: T): void {
        this.items.push(item);
        this.notify({ action: 0, newItem: item });
    }

    remove(index: number): void {
        const [item] = this.items.splice(index, 1);
        this.notify({ action: 1, oldItem: item });
    }

    replace(index: number, item: T): void {
        const oldItem = this.items[index];
        this.items[index] = item;
        this.notify({ action: 2, oldItem, newItem: item });
    }

    private notify(change: Change<T>): void {
        for (const listener of this.listeners) listener(change);
    }
}

function run(data: Uint8Array): number {
    const items = new ObservableList<number>();
    let journal = 0;
    let revision = 0;
    items.subscribe(change => {
        journal += ++revision * (3 * (change.oldItem ?? 0) + (change.newItem ?? 0) + change.action);
    });
    for (const item of data) {
        if (items.length === 0 || (item & 3) === 0) items.add(item);
        else if ((item & 3) === 1) items.remove(item % items.length);
        else items.replace(item % items.length, item);
    }
    return journal;
}

const data = randomBytes(1024, 284724);
let checksum = 0;
for (let rep = 0; rep < 16; rep++) {
    data[rep * 3] ^= rep + 1;
    checksum += run(data);
}
console.log(checksum);
