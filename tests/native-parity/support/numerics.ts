export type Vector2 = [number, number];
export type Vector3 = [number, number, number];
export type Vector4 = [number, number, number, number];
export type Quaternion = Vector4;
export type Plane = Vector4;
export type Matrix3x2 = [number, number, number, number, number, number];
export type Matrix4x4 = [
    number, number, number, number,
    number, number, number, number,
    number, number, number, number,
    number, number, number, number,
];

type Vector = Vector2 | Vector3 | Vector4;
const f = Math.fround;

export function vectorBinary<T extends Vector>(a: T, b: T | number, op: "+" | "-" | "*" | "/"): T {
    return a.map((x, i) => {
        const y = typeof b === "number" ? b : b[i];
        switch (op) {
            case "+": return f(x + y);
            case "-": return f(x - y);
            case "*": return f(x * y);
            case "/": return f(x / y);
        }
    }) as T;
}

export function dot(a: Vector, b: Vector): number {
    let sum = f(a[0] * b[0]);
    for (let i = 1; i < a.length; i++) sum = f(sum + f(a[i] * b[i]));
    return sum;
}

export function cross(a: Vector3, b: Vector3): Vector3 {
    return [
        f(f(a[1] * b[2]) - f(a[2] * b[1])),
        f(f(a[2] * b[0]) - f(a[0] * b[2])),
        f(f(a[0] * b[1]) - f(a[1] * b[0])),
    ];
}

export function distanceSquared<T extends Vector>(a: T, b: T): number {
    const distance = vectorBinary(a, b, "-");
    return dot(distance, distance);
}

export function reflect<T extends Vector>(value: T, normal: T): T {
    return vectorBinary(value, vectorBinary(normal, f(2 * dot(value, normal)), "*"), "-");
}

export function vectorMin<T extends Vector>(a: T, b: T): T {
    return a.map((x, i) => Math.min(x, b[i])) as T;
}

export function vectorMax<T extends Vector>(a: T, b: T): T {
    return a.map((x, i) => Math.max(x, b[i])) as T;
}

export function vectorClamp<T extends Vector>(value: T, lower: T, upper: T): T {
    return vectorMin(vectorMax(value, lower), upper);
}

export function lerp(a: number, b: number, t: number): number {
    return f(f(a * f(1 - t)) + f(b * t));
}

export function vectorLerp<T extends Vector>(a: T, b: T, t: number): T {
    return a.map((x, i) => lerp(x, b[i], t)) as T;
}

export function transform2(v: Vector2, m: Matrix3x2): Vector2 {
    return [
        f(f(f(v[0] * m[0]) + f(v[1] * m[2])) + m[4]),
        f(f(f(v[0] * m[1]) + f(v[1] * m[3])) + m[5]),
    ];
}

export function transformNormal3(v: Vector3, m: Matrix4x4): Vector3 {
    return [
        dot(v, [m[0], m[4], m[8]]),
        dot(v, [m[1], m[5], m[9]]),
        dot(v, [m[2], m[6], m[10]]),
    ];
}

export function transform4(v: Vector4, m: Matrix4x4): Vector4 {
    return [
        dot(v, [m[0], m[4], m[8], m[12]]),
        dot(v, [m[1], m[5], m[9], m[13]]),
        dot(v, [m[2], m[6], m[10], m[14]]),
        dot(v, [m[3], m[7], m[11], m[15]]),
    ];
}

export function conjugate(q: Quaternion): Quaternion {
    return [-q[0], -q[1], -q[2], q[3]];
}

export function multiplyQuaternion(a: Quaternion, b: Quaternion): Quaternion {
    const av: Vector3 = [a[0], a[1], a[2]];
    const bv: Vector3 = [b[0], b[1], b[2]];
    const v = vectorBinary(vectorBinary(vectorBinary(bv, a[3], "*"), vectorBinary(av, b[3], "*"), "+"), cross(av, bv), "+");
    return [v[0], v[1], v[2], f(f(a[3] * b[3]) - dot(av, bv))];
}

export function planeDotCoordinate(plane: Plane, v: Vector3): number {
    return dot(plane, [v[0], v[1], v[2], 1]);
}

export function multiplyMatrix3x2(a: Matrix3x2, b: Matrix3x2): Matrix3x2 {
    const pair = (row: number, col: number): number =>
        f(f(a[row * 2] * b[col]) + f(a[row * 2 + 1] * b[col + 2]));
    return [pair(0, 0), pair(0, 1), pair(1, 0), pair(1, 1),
        f(pair(2, 0) + b[4]), f(pair(2, 1) + b[5])];
}

export function roundUpToPowerOf2(value: number): number {
    if (value === 0 || value > 0x80000000) return 0;
    return (1 << (32 - Math.clz32(value - 1))) >>> 0;
}
