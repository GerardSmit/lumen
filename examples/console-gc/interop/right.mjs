import { current, advance } from "./shared.mjs";
export { advance as step };

const delta = nativeOrder(3);

export function adjust(x) {
    return x + current + delta;
}
