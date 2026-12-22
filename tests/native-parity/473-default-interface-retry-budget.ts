import { sumPairs } from "./support/inputs.ts";

abstract class RetryBudget {
    readonly total: number;
    constructor(total: number) { this.total = total; }
    charge(used: number): number { return this.total > used ? this.total - used : 0; }
}

class FixedBudget extends RetryBudget {}

class ReducedBudget extends RetryBudget {
    override charge(used: number): number { return this.total > 2 * used ? this.total - 2 * used : 0; }
}

function run(a: number, b: number): bigint {
    const policy: RetryBudget = (a & 1) === 0 ? new FixedBudget(a >>> 16) : new ReducedBudget(b >>> 16);
    return BigInt(policy.charge((b & 255) + 1));
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
