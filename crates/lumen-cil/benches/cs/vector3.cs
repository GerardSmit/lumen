using System;

struct Vector3 {
    public float X, Y, Z;

    public Vector3(float x, float y, float z) { X = x; Y = y; Z = z; }

    public static Vector3 operator +(Vector3 a, Vector3 b) => new Vector3(a.X + b.X, a.Y + b.Y, a.Z + b.Z);
    public static Vector3 operator -(Vector3 a, Vector3 b) => new Vector3(a.X - b.X, a.Y - b.Y, a.Z - b.Z);
    public static Vector3 operator *(Vector3 a, float s) => new Vector3(a.X * s, a.Y * s, a.Z * s);

    public float Dot(Vector3 o) => X * o.X + Y * o.Y + Z * o.Z;

    public Vector3 Cross(Vector3 o) => new Vector3(Y * o.Z - Z * o.Y, Z * o.X - X * o.Z, X * o.Y - Y * o.X);
}

class Program {
    static void Main() {
        var pos = new Vector3(0, 0, 0);
        var vel = new Vector3(1, 0.5f, -0.25f);
        var axis = new Vector3(0, 1, 0);
        float energy = 0;
        for (int i = 0; i < 1_000_000; i++) {
            pos = pos + vel * 0.001f;
            vel = vel - pos.Cross(axis) * 0.0001f;
            energy += vel.Dot(vel);
        }
        Console.WriteLine($"{pos.X} {pos.Y} {pos.Z} {energy}");
    }
}
