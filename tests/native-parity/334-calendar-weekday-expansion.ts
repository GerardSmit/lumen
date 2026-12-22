import * as calendar from "./support/calendar.ts";

import * as _dotnetText from "./support/text.ts";

import * as _dotnetParsing from "./support/parsing.ts";

function Run(text: string): number {
    let fields: (string)[] = _dotnetText.split(text, 58, 0);
    let start: bigint = calendar.addDays(calendar.date(2024, 1, 1), _dotnetParsing.parseInt32(fields[0], true));
    let wanted: (string)[] = _dotnetText.split(fields[1], 44, 0);
    let days: number = 0;
    for (let day: number = 0; (day < 14); (day = ((day + 1) | 0))) {
        let name: string = calendar.weekdayName(calendar.dayOfWeek(calendar.addDays(start, day))).slice(0, 0 + 2).toUpperCase();
        if ((wanted.indexOf(name) >= 0)) {
            (days = ((days | ((1 << day) >>> 0)) >>> 0));
        }
    }
    return days;
}

function main(): void {
    let fixtures: (string)[] = ["0:MO,WE,FR", "4:SA,SU", "6:MO", "2:WE,TH", "1:TU,SA", "5:FR"];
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
