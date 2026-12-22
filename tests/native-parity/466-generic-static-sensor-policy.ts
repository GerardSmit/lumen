import { sumPairs } from "./support/inputs.ts";

interface CalibrationPolicy {
    apply(sample: number): bigint;
}

class Linear {
    static apply(sample: number): bigint { return BigInt(7 * sample + 3); }
}

class Quadratic {
    static apply(sample: number): bigint {
        const value = BigInt(sample);
        return value * value / 97n;
    }
}

function convert<T extends CalibrationPolicy>(policy: T, sample: number): bigint {
    return policy.apply(sample);
}

function run(a: number, b: number): bigint {
    return (a & 1) === 0 ? convert(Linear, b & 65535) : convert(Quadratic, b & 65535);
}

console.log(sumPairs(8192, 0x9d034719, run).toString());
