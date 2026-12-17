import { adjust as left } from "./left.mjs";
import { adjust as right, step as advance } from "./right.mjs";

const finalStep = nativeOrder(4);

export function read(x) {
    return left(x) + right(x) + finalStep;
}

export function update(x) {
    return advance(x);
}
