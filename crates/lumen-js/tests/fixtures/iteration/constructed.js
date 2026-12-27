// What a constructor steps through is not constructed itself.
(() => {
  const plain = v => Object.getPrototypeOf(v) === RegExp.prototype;
  function* parts() { yield plain(/a/); yield typeof Number('1') === 'number'; yield plain(RegExp('b')); }
  function Stepped() { this.x = [...parts()]; for (const x of parts()) this.x.push(x); this.target = new.target === Stepped; }
  class Keyed extends Map {
    constructor() { super((function* () { yield [plain(/a/), typeof Number('1')]; })()); this.target = new.target === Keyed; }
  }
  const stepped = new Stepped(), keyed = new Keyed();
  return [
    stepped.x.join(), stepped.target, [...keyed].join(), keyed.target,
    [...new Set(parts())].join(), new Uint8Array(parts()).join(),
    [...new Map(parts().map(x => [plain(/c/), x]))].join(),
  ].join('|');
})()
