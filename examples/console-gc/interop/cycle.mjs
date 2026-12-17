import { stale } from "./early.mjs";

export const future = 7;

export function read(x) {
    return stale + x;
}
