import { cycleChecksum, hashCodeUnits } from "./support/inputs.ts";
import { parseInt32 } from "./support/parsing.ts";

function run(text: string): number {
    const cents = parseInt32(text, true);
    const magnitude = Math.abs(cents);
    const dollars = String(Math.trunc(magnitude / 100)).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
    const remainder = String(magnitude % 100).padStart(2, "0");
    return hashCodeUnits((cents < 0 ? "-$" : "$") + dollars + "." + remainder);
}

console.log(cycleChecksum(["324563", "0", "70", "700", "-9923741", "-1", "990000000"], 1024, run));
