import * as calendar from "./support/calendar.ts";

function Run(text: string): number {
    let instant: calendar.OffsetTime = calendar.parseOffset(text);
    let seconds: bigint = BigInt.asUintN(64, calendar.unixSeconds(instant));
    return (Number(BigInt.asUintN(32, (BigInt.asUintN(64, (seconds ^ (BigInt.asUintN(64, (seconds >> BigInt(32 & 63))))))))) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["2026-12-19T13:15:40\u002B02:00", "2026-12-20T13:15:40\u002B02:00", "2024-02-29T00:15:00-03:30", "2022-10-25T00:10:54\u002B05:45", "2030-01-01T22:58:10-05:00", "1970-01-01T01:00:00\u002B01:00", "1969-12-31T23:59:58\u002B00:00", "2400-02-29T12:05:07-03:30"];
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
