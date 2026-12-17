const shorthand = 2;
module.exports = {
  shorthand,
  method() { return 3; },
  "user-id": 4,
  class: 5,
  "key\"\\\u2028\u2029\n\t": 8,
  details: { nested: true },
  __esModule: true,
};
Object.defineProperty(module.exports, "named", { get() { return 6; } });
