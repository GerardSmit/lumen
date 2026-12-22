import { cycleChecksum } from "./support/inputs.ts";

function run(text: string): number {
    const match = /^([+-]?)([0-9]+(?:\.[0-9]+)*)?(?:,([0-9]*))?$/.exec(text);
    if (match === null || (!match[2] && !match[3])) return 0xFFFFFFFF;
    const sign = match[1] === "-" ? -1n : 1n;
    const whole = (match[2] ?? "0").replaceAll(".", "");
    const fraction = match[3] ?? "";
    const divisor = 10n ** BigInt(fraction.length);
    const cents = sign * BigInt(whole + fraction) * 100n;
    if (cents <= -2147483649n * divisor || cents >= 2147483648n * divisor) return 0xFFFFFFFF;
    return Number(BigInt.asUintN(32, cents / divisor));
}

const fixtures = ["1.234,50", "-725.632,11", "1.000.000", "75,1", ",25", "6.701,888",
    "0", "+42", "1,2.3", "1,2,3", "--20", "2x", "21.474.836,47", "-21.474.836,48", "21.474.836,48"];
console.log(cycleChecksum(fixtures, 1024, run));
