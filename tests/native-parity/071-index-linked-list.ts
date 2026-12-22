class Node {
    Next: number = 0;

    Prev: number = 0;

    Value: number = 0;

    cloneValue(): Node { return Object.assign(Object.create(Node.prototype) as Node, { Next: this.Next, Prev: this.Prev, Value: this.Value }); }
}

class IndexList {
    nodes: (Node)[] = null!;

    freeHead: number = 0;

    Head: number = 0;

    Count: number = 0;

    constructor(capacity: number, first: number) {
        (this.nodes = Array.from({ length: capacity }, () => new Node()));
        for (let i: number = 0; (i < ((capacity - 1) | 0)); (i = ((i + 1) | 0))) {
            (this.nodes[i].Next = ((i + 1) | 0));
        }
        (this.nodes[((capacity - 1) | 0)].Next = ((-1) | 0));
        (this.Head = this.Allocate(first));
        (this.nodes[this.Head].Next = this.Head);
        (this.nodes[this.Head].Prev = this.Head);
    }

    get Capacity(): number { return this.nodes.length; }

    Next(at: number): number {
        return this.nodes[at].Next;
    }

    Prev(at: number): number {
        return this.nodes[at].Prev;
    }

    Value(at: number): number {
        return this.nodes[at].Value;
    }

    Allocate(value: number): number {
        let i: number = this.freeHead;
        (this.freeHead = this.nodes[i].Next);
        (this.nodes[i].Value = value);
        (this.Count = ((this.Count + 1) | 0));
        return i;
    }

    InsertAfter(at: number, value: number): number {
        let i: number = this.Allocate(value);
        let after: number = this.nodes[at].Next;
        (this.nodes[i].Prev = at);
        (this.nodes[i].Next = after);
        (this.nodes[after].Prev = i);
        (this.nodes[at].Next = i);
        return i;
    }

    Remove(at: number): number {
        let prev: number = this.nodes[at].Prev;
        let next: number = this.nodes[at].Next;
        (this.nodes[prev].Next = next);
        (this.nodes[next].Prev = prev);
        if ((this.Head === at)) {
            (this.Head = next);
        }
        (this.nodes[at].Next = this.freeHead);
        (this.freeHead = at);
        (this.Count = ((this.Count - 1) | 0));
        return next;
    }
}

const Capacity: number = 70000;

const Operations: number = 3000000;

function main(): void {
    let list: IndexList = new IndexList(Capacity, 0);
    let seed: number = 99;
    let cursor: number = list.Head;
    let removedSum: bigint = BigInt(0);
    for (let op: number = 1; (op <= Operations); (op = ((op + 1) | 0))) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        let steps: number = (((((((seed >>> 26) >>> 0)) & 15) >>> 0)) | 0);
        if (((((seed & 65536) >>> 0)) !== 0)) {
            for (let s: number = 0; (s < steps); (s = ((s + 1) | 0))) {
                (cursor = list.Next(cursor));
            }
        }
        else {
            for (let s: number = 0; (s < steps); (s = ((s + 1) | 0))) {
                (cursor = list.Prev(cursor));
            }
        }
        if (((((((op % 5) | 0) === 0) || (list.Count >= ((list.Capacity - 1) | 0)))) && (list.Count > 1))) {
            (removedSum = BigInt.asIntN(64, (removedSum + BigInt(list.Value(cursor)))));
            (cursor = list.Remove(cursor));
        }
        else {
            (cursor = list.InsertAfter(cursor, op));
        }
    }
    let weighted: bigint = BigInt(0);
    let at: number = list.Head;
    for (let i: number = 0; (i < list.Count); (i = ((i + 1) | 0))) {
        (weighted = BigInt.asIntN(64, (weighted + BigInt.asIntN(64, (BigInt.asIntN(64, BigInt(list.Value(at))) * BigInt((BigInt(((((i % 7) | 0) + 1) | 0)))))))));
        (at = list.Next(at));
    }
    console.log(String(list.Count));
    console.log(String(removedSum));
    console.log(String(weighted));
    console.log(String(list.Value(list.Head)));
    return;
}

main();
