class Shape {
  static count = 0;
  #id;
  constructor(name) {
    this.name = name;
    this.#id = ++Shape.count;
  }
  get id() { return this.#id; }
  area() { return 0; }
  describe() { return `${this.name}#${this.#id} area=${this.area().toFixed(2)}`; }
  static make(kind, ...args) { return new kind(...args); }
}

class Circle extends Shape {
  constructor(r) { super('circle'); this.r = r; }
  area() { return Math.PI * this.r * this.r; }
}

class Rect extends Shape {
  w = 1;
  h = 1;
  constructor(w, h) { super('rect'); this.w = w; this.h = h; }
  area() { return this.w * this.h; }
  describe() { return 'R:' + super.describe(); }
  set size(v) { this.w = v; this.h = v; }
  get size() { return this.w === this.h ? this.w : -1; }
}

class Square extends Rect {
  constructor(s) { super(s, s); this.name = 'square'; }
}

const shapes = [Shape.make(Circle, 2), Shape.make(Rect, 2, 3), new Square(4)];
for (const s of shapes) console.log(s.describe());
console.log(Shape.count, shapes.map((s) => s.id).join(','));
const sq = shapes[2];
console.log(sq instanceof Square, sq instanceof Rect, sq instanceof Shape, sq instanceof Circle);
sq.size = 5;
console.log(sq.size, sq.area());
shapes[1].w = 7;
console.log(shapes[1].size, Object.keys(shapes[1]).join(','));
console.log(Object.getPrototypeOf(sq) === Square.prototype);

class Stack {
  static #made = 0;
  #items = [];
  constructor() { Stack.#made++; }
  push(v) { this.#items.push(v); return this; }
  pop() { return this.#items.pop(); }
  get size() { return this.#items.length; }
  static get made() { return Stack.#made; }
  static { Stack.tag = 'stack'; }
}
const st = new Stack().push(1).push(2).push(3);
console.log(st.pop(), st.size, new Stack().size, Stack.made, Stack.tag);
