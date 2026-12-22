import * as calendar from "./support/calendar.ts";

function Run(text: string): number {
    let date: bigint = 0n;
    if ((!calendar.tryParseDate(text, { get value(): bigint { return date; }, set value(_reference1Value: bigint) { date = _reference1Value; } }))) {
        return 0;
    }
    return (((((((Math.imul(calendar.year(date), 10000) | 0) + (Math.imul(calendar.month(date), 100) | 0)) | 0) + calendar.day(date)) | 0)) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["2026-12-19", "2000-02-29", "1900-02-28", "2024-02-29", "2025-02-29", "2025-13-01", "0000-01-01", "2024-4-04"];
    let checksum: number = 2166136261;
    for (let rep: number = 0; (rep < 1024); (rep = ((rep + 1) | 0))) {
        for (let i: number = 0; (i < fixtures.length); (i = ((i + 1) | 0))) {
            let input: string = fixtures[(((((i + rep) | 0)) % fixtures.length) | 0)];
            (checksum = (Math.imul((((checksum ^ Run(input)) >>> 0)), 16777619) >>> 0));
        }
    }
    console.log(String(checksum));
    return;
}

main();
