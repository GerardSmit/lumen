interface Point { x: number; y: number }
type Shape = { kind: 'circle'; r: number } | { kind: 'rect'; w: number; h: number };
const Geometry = {
  origin: { x: 0, y: 0 } as Point,
  dist(a: Point, b: Point): number { return Math.hypot(a.x - b.x, a.y - b.y); },
  area(s: Shape): number {
    switch (s.kind) {
      case 'circle': return Math.round(Math.PI * s.r * s.r * 100) / 100;
      case 'rect': return s.w * s.h;
    }
  },
};
function size(v: string): number;
function size(v: unknown[]): number;
function size(v: string | unknown[]): number { return v.length; }
console.log(Geometry.dist(Geometry.origin, { x: 3, y: 4 }));
console.log(Geometry.area({ kind: 'circle', r: 2 }), Geometry.area({ kind: 'rect', w: 2, h: 5 }));
console.log(size('abc'), size([1, 2]));
let value: number | string = 3;
value = String(value) + '!';
console.log(value, typeof value);
const tuple: [number, string?] = [1];
console.log(tuple.length);
declare const maybe: number | undefined;
console.log(maybe ?? 'unset');
