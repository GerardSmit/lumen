interface Item {
  id: number;
  label: string;
  weight?: number;
}

interface Point {
  x: number;
  y: number;
  weight?: number;
  tag?: string;
}

function derive(n: number): number {
  let s = 1;
  for (let i = 0; i < n; i++) s = (s * 5 + i) % 13;
  return s;
}

function total<T extends { weight?: number }>(items: T[], fallback: number): number {
  let sum = 0;
  for (const item of items) sum += item.weight ?? fallback;
  return sum;
}

function pick<T, K extends keyof T>(items: T[], key: K): T[K][] {
  const out: T[K][] = [];
  for (let i = 0; i < items.length; i++) out.push(items[i][key]);
  return out;
}

function items(count: number): Item[] {
  const list: Item[] = [];
  for (let i = 0; i < count; i++) {
    const item: Item = { id: i, label: 'item' + i };
    if (i % 2 === 0) item.weight = i * 1.5;
    list.push(item);
  }
  return list;
}

function points(count: number): Point[] {
  const list: Point[] = [];
  for (let i = 0; i < count; i++) {
    const p: Point = { x: derive(i), y: i };
    if (derive(i) % 3 === 0) p.tag = 'p' + i;
    list.push(p);
  }
  return list;
}

const a = items(derive(3) % 4 + 3);
console.log(a.length, total(a, 1), pick(a, 'label').join(','));
const b = points(derive(4) % 4 + 3);
console.log(b.length, total(b, 2), pick(b, 'x').join(','));
console.log(pick(b, 'tag').map((t) => String(t)).join(','), pick(a, 'weight').length);
console.log(total<Item>([], 7), total([{ weight: 0 }, {}], 4));
