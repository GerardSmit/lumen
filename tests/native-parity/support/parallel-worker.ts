import { workerData } from "node:worker_threads";
import { awaitChange, consumeSignal, signal } from "./parallel.ts";
import type { Work } from "./parallel.ts";

const { operation, lane, data, control } = workerData as Work;

function reduce(): void {
    let total = 0n;
    for (let index = lane; index < data.length / 4; index += 4) {
        const i = index * 4;
        const revenue = data[i] * data[i + 1];
        const cost = data[i + 2] * 19;
        if (data[i + 3] < 197 && revenue >= cost) total += BigInt(index + 1) * BigInt(revenue - cost);
    }
    Atomics.add(new BigInt64Array(control), 0, total);
}

function peaks(): void {
    const state = new Int32Array(control);
    let peak = 0;
    for (let i = lane * 256; i < (lane + 1) * 256; i++) peak = Math.max(peak, data[i] ^ (i >>> 2));
    Atomics.store(state, lane, peak);
    Atomics.sub(state, 3, 1);
    Atomics.notify(state, 3);
}

function semaphore(): void {
    const state = new Int32Array(control);
    const permits = 0;
    const active = 1;
    const invalid = 2;
    const attempts = 3;
    const contended = 4;
    const lanes = 4;
    const tryAcquire = (): boolean => {
        for (;;) {
            const available = Atomics.load(state, permits);
            if (available === 0) return false;
            if (Atomics.compareExchange(state, permits, available, available - 1) === available) return true;
        }
    };
    const signalAttempt = (): void => {
        Atomics.add(state, attempts, 1);
        Atomics.notify(state, attempts);
    };
    let sum = 0;
    for (let job = lane; job < data.length; job += lanes) {
        const first = job === lane;
        const entered = first && tryAcquire();
        if (first && !entered) {
            Atomics.add(state, contended, 1);
            signalAttempt();
        }
        if (!entered) {
            while (!tryAcquire()) Atomics.wait(state, permits, 0);
        }
        if (Atomics.add(state, active, 1) + 1 > 2) Atomics.store(state, invalid, 1);
        if (first && entered) {
            signalAttempt();
            for (;;) {
                const arrived = Atomics.load(state, attempts);
                if (arrived === lanes) break;
                Atomics.wait(state, attempts, arrived);
            }
        }
        let value = data[job];
        for (let round = 0; round < 8; round++) value = ((value * 29) ^ (job + round)) & 65535;
        sum += value;
        Atomics.sub(state, active, 1);
        Atomics.add(state, permits, 1);
        Atomics.notify(state, permits, 1);
    }
    Atomics.store(state, 5 + lane, sum);
}

function tickets(): void {
    const state = new Int32Array(control);
    for (let i = lane; i < data.length; i += 4) {
        const ticket = Atomics.add(state, 0, 1) + 1;
        state[1 + ticket] = i + 1;
    }
}

function handoff(): void {
    const state = new Int32Array(control);
    let read = 0;
    let total = 0;
    while (read < data.length) {
        const written = Atomics.load(state, 0);
        if (read === written) {
            awaitChange(state, 0, written);
            continue;
        }
        total += (read + 1) * state[4 + (read & 31)];
        Atomics.store(state, 1, ++read);
        Atomics.notify(state, 1);
    }
    while (Atomics.load(state, 2) === 0) awaitChange(state, 2, 0);
    Atomics.store(state, 3, total);
}

function counters(): void {
    const counts = new Int32Array(control);
    for (let i = lane; i < data.length; i += 4) {
        const key = data[i] & 31;
        const delta = 1 + (data[(i + 17) & 1023] >>> 2);
        Atomics.add(counts, key, delta);
    }
}

function barrier(): void {
    const state = new Int32Array(control);
    const first = lane * 256;
    const last = first + 256;
    let local = 0;
    for (let i = first; i < last; i++) local += data[i] - 96;
    Atomics.store(state, 1 + lane, local);
    Atomics.add(state, 0, 1);
    Atomics.notify(state, 0);
    for (;;) {
        const arrived = Atomics.load(state, 0);
        if (arrived === 4) break;
        awaitChange(state, 0, arrived);
    }
    let prefix = 0;
    for (let i = 0; i < lane; i++) prefix += state[1 + i];
    let total = 0;
    for (let i = first; i < last; i++) {
        prefix += data[i] - 96;
        total += (i + 1) * prefix;
    }
    Atomics.store(state, 5 + lane, total);
}

function earliest(): void {
    const state = new Int32Array(control);
    for (let i = lane * 256; i < (lane + 1) * 256; i++) {
        let observed = Atomics.load(state, 0);
        if (i >= observed) break;
        if (data[i] !== 255) continue;
        while (i < observed) {
            const previous = Atomics.compareExchange(state, 0, observed, i);
            if (previous === observed) break;
            observed = previous;
        }
        break;
    }
}

function lazy(): void {
    const state = new Int32Array(control);
    if (Atomics.compareExchange(state, 0, 0, 1) === 0) {
        Atomics.add(state, 1, 1);
        for (let i = 0; i < 128; i++) state[2 + (data[i] & 31)] += 1 + (data[i] >>> 5);
        Atomics.store(state, 0, 2);
        Atomics.notify(state, 0);
    } else {
        while (Atomics.load(state, 0) !== 2) awaitChange(state, 0, 1);
    }
    let sum = 0;
    for (let i = 128 + lane; i < data.length; i += 4) sum += (i + 1) * state[2 + (data[i] & 31)];
    Atomics.store(state, 34 + lane, sum);
}

function balances(): void {
    const state = new Int32Array(control, 0, 4);
    const outputs = new BigInt64Array(control, 16, 4);
    const begin = state[3];
    const end = Math.min(begin + 256, data.length);
    let total = 0n;
    for (let i = begin + lane; i < end; i += 4) {
        const value = data[i];
        if ((value & 7) === 0) {
            for (;;) {
                const lock = Atomics.compareExchange(state, 0, 0, -1);
                if (lock === 0) break;
                awaitChange(state, 0, lock);
            }
            state[1] -= value;
            state[2] += value;
            Atomics.store(state, 0, 0);
            Atomics.notify(state, 0);
        } else {
            for (;;) {
                const readers = Atomics.load(state, 0);
                if (readers < 0) awaitChange(state, 0, readers);
                else if (Atomics.compareExchange(state, 0, readers, readers + 1) === readers) break;
            }
            total += BigInt(i + 1) * BigInt(state[1] + state[2]);
            if (Atomics.sub(state, 0, 1) === 1) Atomics.notify(state, 0);
        }
    }
    Atomics.store(outputs, lane, total);
}

function fanout(): void {
    const state = new Int32Array(control);
    let score = 0;
    for (let i = lane * 256; i < (lane + 1) * 256; i++) score = (score * 37 + (data[i] ^ i)) & 65535;
    const predecessor = [2, 3, -1, 0][lane];
    if (predecessor >= 0) {
        while (Atomics.load(state, 5 + predecessor) === 0) awaitChange(state, 5 + predecessor, 0);
    }
    const order = Atomics.add(state, 0, 1);
    state[9 + order] = lane;
    state[1 + lane] = score;
    signal(state, 5 + lane);
}

function journal(): void {
    const state = new Int32Array(control);
    const local: number[] = [];
    for (let i = lane; i < data.length; i += 4) if ((data[i] & 3) !== 0) local.push(i, data[i] ^ (i >>> 2));
    state.set(local, lane * 513 + 1);
    state[lane * 513] = local.length / 2;
}

function mailbox(): void {
    const state = new Int32Array(control);
    for (let i = 0; i < data.length; i++) {
        consumeSignal(state, 0);
        const request = state[2];
        state[3] = (request * 17 + (request >>> 5)) & 65535;
        signal(state, 1);
    }
}

switch (operation) {
    case "reduce": reduce(); break;
    case "peaks": peaks(); break;
    case "semaphore": semaphore(); break;
    case "tickets": tickets(); break;
    case "handoff": handoff(); break;
    case "counters": counters(); break;
    case "barrier": barrier(); break;
    case "earliest": earliest(); break;
    case "lazy": lazy(); break;
    case "balances": balances(); break;
    case "fanout": fanout(); break;
    case "journal": journal(); break;
    case "mailbox": mailbox(); break;
}
