import { sumPairs } from "./support/inputs.ts";

type Register = { value: number };

function selectRegister(useLeft: boolean, left: Register, right: Register): Register {
    return useLeft ? left : right;
}

function run(a: number, b: number): bigint {
    const left = { value: a >>> 8 };
    const right = { value: b >>> 8 };
    const selected = selectRegister((a & 1) === 0, left, right);
    selected.value ^= b & 65535;
    return BigInt(left.value) + 3n * BigInt(right.value);
}

const left = { value: 5 };
const right = { value: 9 };
selectRegister(true, left, right).value ^= 3;
if (Number(left.value) !== 6 || Number(right.value) !== 9) throw new Error("Left register was not selected");
selectRegister(false, left, right).value ^= 12;
if (Number(left.value) !== 6 || Number(right.value) !== 5) throw new Error("Right register was not selected");
console.log(sumPairs(8192, 0x9d034719, run).toString());
