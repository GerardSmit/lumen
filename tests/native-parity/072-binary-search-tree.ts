class Node {
    Key: number = 0;

    Count: number = 1;

    Left: Node | null = null!;

    Right: Node | null = null!;

    constructor(key: number) {
        (this.Key = key);
    }
}

class BinarySearchTree {
    root: Node | null = null!;

    Add(key: number): boolean {
        if ((this.root === null)) {
            (this.root = new Node(key));
            return true;
        }
        let n: Node = this.root;
        while (true) {
            if ((key === n.Key)) {
                (n.Count = ((n.Count + 1) | 0));
                return false;
            }
            if ((key < n.Key)) {
                if ((n.Left === null)) {
                    (n.Left = new Node(key));
                    return true;
                }
                (n = n.Left);
            }
            else {
                if ((n.Right === null)) {
                    (n.Right = new Node(key));
                    return true;
                }
                (n = n.Right);
            }
        }
    }

    CountOf(key: number): number {
        let n: Node = this.root;
        while ((n !== null)) {
            if ((key === n.Key)) {
                return n.Count;
            }
            (n = ((key < n.Key) ? n.Left : n.Right));
        }
        return 0;
    }

    get Height(): number { return BinarySearchTree.HeightOf(this.root); }

    static HeightOf(n: Node): number {
        return ((n === null) ? 0 : ((1 + (Math.max(BinarySearchTree.HeightOf(n.Left), BinarySearchTree.HeightOf(n.Right)) | 0)) | 0));
    }

    Fingerprint(): bigint {
        return BinarySearchTree.InOrder(this.root, BigInt(0));
    }

    static InOrder(n: Node, acc: bigint): bigint {
        while ((n !== null)) {
            (acc = BinarySearchTree.InOrder(n.Left, acc));
            (acc = BigInt.asIntN(64, (BigInt.asIntN(64, (BigInt.asIntN(64, (acc * BigInt(3))) + BigInt(((n.Key % 1000) | 0)))) + BigInt(n.Count))));
            (acc = BigInt.asIntN(64, (acc & 281474976710655n)));
            (n = n.Right);
        }
        return acc;
    }
}

const Inserts: number = 200000;

const Lookups: number = 1000000;

function main(): void {
    let tree: BinarySearchTree = new BinarySearchTree();
    let seed: number = 31337;
    let distinct: number = 0;
    for (let i: number = 0; (i < Inserts); (i = ((i + 1) | 0))) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        if (tree.Add(((((seed >>> 13) >>> 0)) | 0))) {
            (distinct = ((distinct + 1) | 0));
        }
    }
    let hits: bigint = BigInt(0);
    let misses: number = 0;
    for (let i: number = 0; (i < Lookups); (i = ((i + 1) | 0))) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        let c: number = tree.CountOf(((((seed >>> 13) >>> 0)) | 0));
        if ((c === 0)) {
            (misses = ((misses + 1) | 0));
        }
        else {
            (hits = BigInt.asIntN(64, (hits + BigInt(c))));
        }
    }
    console.log(String(distinct));
    console.log(String(hits));
    console.log(String(misses));
    console.log(String(tree.Height));
    console.log(String(tree.Fingerprint()));
    return;
}

main();
