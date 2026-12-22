const dataLength = 2211;
const repetitions = 64;
const sectorWidth = 64;
const stripeWidth = 4 * sectorWidth;

function reconstruct(first: Uint8Array, second: Uint8Array, parity: Uint8Array, recovered: Uint8Array): void {
    for (let i = 0; i < recovered.length; i++) recovered[i] = first[i] ^ second[i] ^ parity[i];
}

function run(data: Uint8Array, missing: number): number {
    const first = (missing + 1) % 3;
    const second = (missing + 2) % 3;
    const repaired = new Uint8Array(sectorWidth);
    let result = 2166136261;
    for (let i = 0; i + stripeWidth <= data.length; i += stripeWidth) {
        const firstStart = i + first * sectorWidth;
        const secondStart = i + second * sectorWidth;
        const parityStart = i + 3 * sectorWidth;
        reconstruct(
            data.subarray(firstStart, firstStart + sectorWidth),
            data.subarray(secondStart, secondStart + sectorWidth),
            data.subarray(parityStart, parityStart + sectorWidth),
            repaired,
        );
        for (let j = 0; j < repaired.length; j++) {
            if (repaired[j] !== data[i + missing * sectorWidth + j]) {
                throw new Error("The reconstructed sector differs from the original.");
            }
        }
        for (const value of repaired) result = Math.imul(result ^ value, 16777619);
    }
    return result >>> 0;
}

function main(): void {
    let state = 0x9d034719;
    const data = new Uint8Array(dataLength);
    for (let i = 0; i < data.length; i++) {
        state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
        data[i] = state >>> 24;
    }
    for (let stripe = 0; stripe + stripeWidth <= data.length; stripe += stripeWidth) {
        for (let i = 0; i < sectorWidth; i++) {
            data[stripe + 3 * sectorWidth + i] =
                data[stripe + i] ^ data[stripe + sectorWidth + i] ^ data[stripe + 2 * sectorWidth + i];
        }
    }
    let checksum = 0;
    for (let i = 0; i < repetitions; i++) checksum += run(data, i % 3);
    console.log(checksum);
}

main();
