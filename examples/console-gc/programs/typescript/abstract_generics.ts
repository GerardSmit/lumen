abstract class Repository<T extends { id: number }> {
  protected items = new Map<number, T>();
  protected readonly name: string;
  private limit: number;
  constructor(name: string, limit: number = 3) {
    this.name = name;
    this.limit = limit;
  }
  abstract validate(item: T): boolean;
  add(item: T): boolean {
    if (this.items.size >= this.limit || !this.validate(item)) return false;
    this.items.set(item.id, item);
    return true;
  }
  get count(): number { return this.items.size; }
  find<K extends keyof T>(key: K, value: T[K]): T | undefined {
    for (const it of this.items.values()) if (it[key] === value) return it;
    return undefined;
  }
}
interface User { id: number; name: string }
class UserRepo extends Repository<User> {
  constructor() { super('users', 2); }
  validate(u: User): boolean { return u.name.length > 0; }
}
const repo = new UserRepo();
console.log(repo.add({ id: 1, name: 'ann' }), repo.add({ id: 2, name: '' }), repo.add({ id: 3, name: 'bob' }), repo.add({ id: 4, name: 'cy' }));
console.log(repo.count, repo.find('name', 'bob')?.id, repo.find('id', 9));
function identity<T>(v: T): T { return v; }
function pair<A, B>(a: A, b: B): [A, B] { return [a, b]; }
console.log(identity<string>('s'), pair(1, 'x').join('-'));
class Stack<T> {
  private data: T[] = [];
  push(v: T): this { this.data.push(v); return this; }
  pop(): T | undefined { return this.data.pop(); }
  get size() { return this.data.length; }
}
const st = new Stack<number>().push(1).push(2);
console.log(st.pop(), st.size);
type Mapper<T, U> = (v: T) => U;
const mapAll = <T, U>(xs: T[], f: Mapper<T, U>): U[] => xs.map(f);
console.log(mapAll([1, 2, 3], (n) => n * n).join(','));
