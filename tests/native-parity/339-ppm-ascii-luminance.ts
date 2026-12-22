import { cycleChecksum } from "./support/inputs.ts";
import { parseInt32 } from "./support/parsing.ts";

function run(text: string): number {
    const tokens = text.trim().split(/\s+/);
    const pixels = parseInt32(tokens[1], true) * parseInt32(tokens[2], true);
    const maximum = parseInt32(tokens[3], true);
    let hash = 0;
    for (let i = 0; i < pixels; i++) {
        const red = parseInt32(tokens[4 + i * 3], true);
        const green = parseInt32(tokens[5 + i * 3], true);
        const blue = parseInt32(tokens[6 + i * 3], true);
        const luma = Math.trunc((77 * red + 150 * green + 29 * blue) * 255 / (256 * maximum));
        hash = (Math.imul(hash, 31) + luma) >>> 0;
    }
    return hash;
}

const fixtures = ["P3 2 1 255 255 0 0 30 100 200", "P3 2 2 255 0 0 0 255 255 255 80 128 12 70 40 22",
    "P3 1 1 1023 900 200 500", "P3 1 3 255\n1 2 3\n51 42 13\n123 193 233"];
console.log(cycleChecksum(fixtures, 1024, run));
