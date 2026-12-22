import * as calendar from "./support/calendar.ts";

function Run(text: string): number {
    let duration: bigint = calendar.parseClock(text);
    return ((Number(duration) / 10000000) >>> 0);
}

function main(): void {
    let fixtures: (string)[] = ["00:00:00", "02:53:40", "23:59:59", "00:00:59", "12:01:06", "01:59:22"];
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
