import { current } from "./shared.mjs";

const snapshot = current;
const delta = nativeOrder(2);

export function adjust(x) {
    return x + snapshot + delta;
}
