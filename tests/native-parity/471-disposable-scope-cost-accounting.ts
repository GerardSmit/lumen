import { sumPairs } from "./support/inputs.ts";

class Ledger {
    cost: number;
    trace = 2166136261;
    disposals = 0;

    constructor(cost: number) { this.cost = cost; }

    record(stage: number): void {
        this.trace = Math.imul(Math.imul(this.trace ^ stage, 16777619) ^ this.cost, 16777619) >>> 0;
    }
}

class Ticket {
    readonly units: number;
    private readonly ledger: Ledger;
    private readonly stage: number;

    constructor(ledger: Ledger, units: number, stage: number) {
        this.ledger = ledger;
        this.units = units;
        this.stage = stage;
    }

    dispose(): void {
        this.ledger.cost = (this.ledger.cost + 3 * this.units) >>> 0;
        this.ledger.disposals++;
        this.ledger.record(this.stage);
    }
}

class ScopeFailure extends Error {}

function perform(ledger: Ledger, a: number, b: number): void {
    const outer = new Ticket(ledger, (b & 255) + 1, 7);
    try {
        ledger.record(1);
        const inner = new Ticket(ledger, ((b >>> 8) & 255) + 1, 5);
        try {
            ledger.record(2);
            ledger.cost = (ledger.cost + outer.units * (a >>> 24) + inner.units * ((a >>> 16) & 255)) >>> 0;
            ledger.record(3);
            switch (a & 15) {
                case 0: return;
                case 1: throw new ScopeFailure();
                default: ledger.record(4);
            }
        } finally {
            inner.dispose();
        }
        ledger.record(6);
    } finally {
        outer.dispose();
    }
}

function run(a: number, b: number): bigint {
    const ledger = new Ledger(a & 65535);
    try {
        perform(ledger, a, b);
    } catch (error) {
        if (!(error instanceof ScopeFailure)) throw error;
        ledger.record(8);
    }
    if (ledger.disposals !== 2) throw new Error("Each scope must dispose once");
    return (BigInt(ledger.trace) << 32n) | BigInt(ledger.cost);
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
