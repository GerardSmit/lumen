function collect() { return arguments; }
function fail() { throw new Error('unexpected public call'); }
const keys = Object.keys, create = Object.create, define = Object.defineProperty;
const get = Object.getOwnPropertyDescriptor, names = Object.getOwnPropertyNames;
const target = {}, proxy = new Proxy(target, {});
Object.create = Object.defineProperty = Object.keys = fail;
Object.getOwnPropertyDescriptor = Object.getOwnPropertyNames = fail;
const a = collect(7, 9);
const ok = Reflect.defineProperty(proxy, 'x', { value: a[1], enumerable: true });
const d = Reflect.getOwnPropertyDescriptor(proxy, 'x');
const result = [a.length, ok, d.value, Reflect.ownKeys(target).join(), Object.values(proxy).join()];
Object.create = create;
Object.defineProperty = define;
Object.keys = keys;
Object.getOwnPropertyDescriptor = get;
Object.getOwnPropertyNames = names;
console.log(result.join('|'));
