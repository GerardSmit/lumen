class ByteTrie {
    firstChild: Int32Array = new Int32Array(16);

    nextSibling: Int32Array = new Int32Array(16);

    terminal: Int32Array = new Int32Array(16);

    label: Uint8Array = new Uint8Array(16);

    count: number = 0;

    constructor() {
        this.NewNode(0);
    }

    get NodeCount(): number { return this.count; }

    NewNode(b: number): number {
        if ((this.count === this.label.length)) {
            let capacity: number = (Math.imul(this.count, 2) | 0);
            let fc: Int32Array = new Int32Array(capacity);
            let ns: Int32Array = new Int32Array(capacity);
            let te: Int32Array = new Int32Array(capacity);
            let la: Uint8Array = new Uint8Array(capacity);
            for (let i: number = 0; (i < this.count); (i = ((i + 1) | 0))) {
                (fc[i] = this.firstChild[i]);
                (ns[i] = this.nextSibling[i]);
                (te[i] = this.terminal[i]);
                (la[i] = this.label[i]);
            }
            (this.firstChild = fc);
            (this.nextSibling = ns);
            (this.terminal = te);
            (this.label = la);
        }
        let n: number = (this.count++);
        (this.firstChild[n] = ((-1) | 0));
        (this.nextSibling[n] = ((-1) | 0));
        (this.terminal[n] = 0);
        (this.label[n] = b);
        return n;
    }

    Child(node: number, b: number): number {
        let c: number = this.firstChild[node];
        while (((c >= 0) && (this.label[c] !== b))) {
            (c = this.nextSibling[c]);
        }
        return c;
    }

    Insert(word: Uint8Array, length: number): boolean {
        let node: number = 0;
        for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
            let c: number = this.Child(node, word[i]);
            if ((c < 0)) {
                (c = this.NewNode(word[i]));
                (this.nextSibling[c] = this.firstChild[node]);
                (this.firstChild[node] = c);
            }
            (node = c);
        }
        return ((() => { const prior = this.terminal[node]; this.terminal[node] = ((prior + 1) | 0); return prior; })() === 0);
    }

    PrefixDepth(word: Uint8Array, length: number, exact: { value: number }): number {
        let node: number = 0;
        for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
            let c: number = this.Child(node, word[i]);
            if ((c < 0)) {
                (exact.value = 0);
                return i;
            }
            (node = c);
        }
        (exact.value = this.terminal[node]);
        return length;
    }
}

const Words: number = 300000;

const Queries: number = 300000;

let seed: number = 8191;

function NextWord(word: Uint8Array): number {
    (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
    let length: number = ((3 + (((((((seed >>> 28) >>> 0)) % 8) >>> 0)) | 0)) | 0);
    for (let i: number = 0; (i < length); (i = ((i + 1) | 0))) {
        (seed = (((Math.imul(seed, 1664525) >>> 0) + 1013904223) >>> 0));
        (word[i] = ((((97 + (((seed >>> 28) >>> 0))) >>> 0)) & 255));
    }
    return length;
}

function main(): void {
    let trie: ByteTrie = new ByteTrie();
    let word: Uint8Array = new Uint8Array(16);
    let distinct: number = 0;
    for (let w: number = 0; (w < Words); (w = ((w + 1) | 0))) {
        let length: number = NextWord(word);
        if (trie.Insert(word, length)) {
            (distinct = ((distinct + 1) | 0));
        }
    }
    let depthSum: bigint = BigInt(0);
    let exactHits: number = 0;
    let multiplicity: bigint = BigInt(0);
    for (let q: number = 0; (q < Queries); (q = ((q + 1) | 0))) {
        let length: number = NextWord(word);
        let exact: number = 0;
        (depthSum = BigInt.asIntN(64, (depthSum + BigInt(trie.PrefixDepth(word, length, { get value(): number { return exact; }, set value(_reference1Value: number) { exact = _reference1Value; } })))));
        if ((exact > 0)) {
            (exactHits = ((exactHits + 1) | 0));
            (multiplicity = BigInt.asIntN(64, (multiplicity + BigInt(exact))));
        }
    }
    console.log(String(distinct));
    console.log(String(trie.NodeCount));
    console.log(String(depthSum));
    console.log(String(exactHits));
    console.log(String(multiplicity));
    return;
}

main();
