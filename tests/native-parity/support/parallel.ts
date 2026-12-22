import { Worker } from "node:worker_threads";
import { randomBytes } from "./inputs.ts";

export type Operation = "reduce" | "peaks" | "semaphore" | "tickets" | "handoff" | "counters" |
    "barrier" | "earliest" | "lazy" | "balances" | "fanout" | "journal" | "mailbox";

export type Work = {
    operation: Operation;
    lane: number;
    data: Int32Array;
    control: SharedArrayBuffer;
};

export function startWorkers(operation: Operation, lanes: number, data: Int32Array,
                             control: SharedArrayBuffer): Promise<void> {
    const workers = Array.from({ length: lanes }, (_, lane) => {
        const work: Work = { operation, lane, data, control };
        return new Worker(new URL("./parallel-worker.ts", import.meta.url), { workerData: work });
    });
    const exits = workers.map(worker => new Promise<void>((resolve, reject) => {
        worker.once("error", reject);
        worker.once("exit", code => code === 0 ? resolve() : reject(new Error("Worker exited with status " + code)));
    }));
    return Promise.all(exits).then(() => undefined, async error => {
        await Promise.all(workers.map(worker => worker.terminate()));
        throw error;
    });
}

export function sharedCopy(bytes: Uint8Array): Int32Array {
    const data = new Int32Array(new SharedArrayBuffer(bytes.length * Int32Array.BYTES_PER_ELEMENT));
    data.set(bytes);
    return data;
}

export async function repeatParallel(seed: number, run: (data: Int32Array) => number | Promise<number>): Promise<number> {
    const data = sharedCopy(randomBytes(1024, seed));
    let checksum = 0;
    for (let rep = 0; rep < 4; rep++) {
        data[rep * 3] ^= rep + 1;
        checksum += await run(data);
    }
    return checksum;
}

export function awaitChange(state: Int32Array, index: number, previous: number): void {
    if (Atomics.wait(state, index, previous, 30_000) === "timed-out") {
        throw new Error("Worker synchronization timed out");
    }
}

export function signal(state: Int32Array, index: number): void {
    Atomics.store(state, index, 1);
    Atomics.notify(state, index);
}

export function consumeSignal(state: Int32Array, index: number): void {
    while (Atomics.compareExchange(state, index, 1, 0) !== 1) awaitChange(state, index, 0);
}
