import common, {
  direct, shorthand, method, "user-id" as user, class as keyword, named, assigned,
} from "./forward.cjs";
import * as ns from "./forward.cjs";

globalThis.result = JSON.stringify([
  direct, shorthand, method(), user, keyword, named, assigned,
  ns["key\"\\\u2028\u2029\n\t"],
  common === ns.default, "nested" in ns, "__esModule" in ns,
]);
