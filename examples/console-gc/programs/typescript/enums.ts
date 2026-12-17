const Direction = { Up: 0, Down: 1, Left: 10, Right: 11 } as const;
type Direction = (typeof Direction)[keyof typeof Direction];
type Color = 'RED' | 'GREEN' | 'BLUE';
const colors: readonly Color[] = ['RED', 'GREEN', 'BLUE'];
function describe(d: Direction): string {
  switch (d) {
    case Direction.Up: return 'up';
    case Direction.Down: return 'down';
    default: return 'other:' + d;
  }
}
console.log(describe(Direction.Up), describe(Direction.Right), describe(Direction.Left));
console.log(Object.keys(Direction).join(','), Object.values(Direction).join(','));
const isColor = (v: string): v is Color => (colors as readonly string[]).includes(v);
console.log(isColor('RED'), isColor('PINK'));
const names = { A: 1, B: 2 } satisfies Record<string, number>;
console.log(names.A + names.B);
const lookup: { [K in Color]: number } = { RED: 1, GREEN: 2, BLUE: 3 };
console.log(colors.map((c) => c + lookup[c]).join(','));
