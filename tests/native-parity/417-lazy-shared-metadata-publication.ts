import { repeatParallel, startWorkers } from "./support/parallel.ts";

async function run(data: Int32Array): Promise<number> {
    const control = new SharedArrayBuffer(38 * 4);
    await startWorkers("lazy", 4, data, control);
    const state = new Int32Array(control);
    return state[1] === 1 ? state.subarray(34).reduce((total, count) => total + count, 0) : -1;
}

console.log(await repeatParallel(299823, run));
