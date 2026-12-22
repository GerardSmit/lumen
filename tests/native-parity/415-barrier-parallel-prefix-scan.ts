import { repeatParallel, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(9 * 4);
    await startWorkers("barrier", 4, data, control);
    const outputs = new Int32Array(control).subarray(5);
    return outputs.reduce((total, output) => total + output, 0);
}

console.log(await repeatParallel(298385, run));
