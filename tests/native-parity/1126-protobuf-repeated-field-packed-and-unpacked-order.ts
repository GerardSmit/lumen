import * as binary from "./support/binary.ts";

function Read(data: Uint8Array, offset: { value: number }): number {
    let result: number = 0;
    for (let shift: number = 0; ; (shift = ((shift + 7) | 0))) {
        let next: number = data[(offset.value++)];
        (result = ((result | ((((((next & 127) | 0)) >>> 0) << shift) >>> 0)) >>> 0));
        if (((((next & 128) | 0)) === 0)) {
            return result;
        }
    }
}

function Project(input: string): string {
    let data: Uint8Array = binary.hexBytes(input);
    let values: (number)[] = [];
    for (let offset: number = 0; (offset < data.length); ) {
        let tag: number = Read(data, { get value(): number { return offset; }, set value(_reference1Value: number) { offset = _reference1Value; } });
        if (((((tag & 7) >>> 0)) === 2)) {
            let width: number = (Read(data, { get value(): number { return offset; }, set value(_reference2Value: number) { offset = _reference2Value; } }) | 0);
            let after: number = ((offset + width) | 0);
            if ((((tag >>> 3) >>> 0) === 1)) {
                while ((offset < after)) {
                    values.push(Read(data, { get value(): number { return offset; }, set value(_reference3Value: number) { offset = _reference3Value; } }));
                }
            }
            (offset = after);
        }
        else {
            let value: number = Read(data, { get value(): number { return offset; }, set value(_reference4Value: number) { offset = _reference4Value; } });
            if ((((tag >>> 3) >>> 0) === 1)) {
                values.push(value);
            }
        }
    }
    return Array.from(values).join(",");
}

const Examples: ([string, string])[] = [["080110630A03AC02000807", "1,300,0,7"], ["0A0201021201070803", "1,2,3"], ["0A000800", "0"], ["100A", ""], ["", ""]];

function Run(): number {
    let hash: number = 2166136261;
    for (const [input, expected] of Examples) {
        let result: string = Project(input);
        if ((!(result === expected))) {
            throw new Error(("" + "For \u0027" + input + "\u0027 got \u0027" + result + "\u0027, expected \u0027" + expected + "\u0027."));
        }
        for (const value of new TextEncoder().encode(result)) {
            (hash = (Math.imul((((hash ^ value) >>> 0)), 16777619) >>> 0));
        }
        (hash = (Math.imul((((hash ^ 255) >>> 0)), 16777619) >>> 0));
    }
    return hash;
}

function main(): void {
    let checksum: bigint = BigInt(0);
    for (let repeat: number = 0; (repeat < 256); (repeat = ((repeat + 1) | 0))) {
        (checksum = BigInt.asUintN(64, (checksum + BigInt(Run()))));
    }
    console.log(String(checksum));
    return;
}

main();
