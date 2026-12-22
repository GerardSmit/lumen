import { cycleChecksum, hashCodeUnits } from "./support/inputs.ts";

const fixtures = ["plain text", "line\nnext", "hello\tworld", 'quote " slash \\', "a\b\f\rc", "<markup>"];
console.log(cycleChecksum(fixtures, 1024, text => hashCodeUnits(JSON.stringify(text))));
