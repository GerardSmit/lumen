var m = Mat3.Translate(2, 3) * Mat3.Rotate(MathF.PI / 2) * Mat3.Scale(2, 2);
var v = m.Apply(1, 0); Console.WriteLine($"{v.Item1:F3} {v.Item2:F3}");
var id = Mat3.Identity; Console.WriteLine(id.Apply(5, 6));
var q = Mat3.Rotate(0.5f) * Mat3.Rotate(-0.5f); Console.WriteLine(MathF.Abs(q.M[0] - 1) < 1e-6 && MathF.Abs(q.M[1]) < 1e-6);
Console.WriteLine(string.Join(",", m.M.Select(x => x.ToString("F2"))));
readonly struct Mat3(float[] m) { public readonly float[] M = m;
  public static Mat3 Identity => new(new float[] { 1, 0, 0, 0, 1, 0, 0, 0, 1 });
  public static Mat3 Translate(float x, float y) => new(new float[] { 1, 0, x, 0, 1, y, 0, 0, 1 });
  public static Mat3 Scale(float x, float y) => new(new float[] { x, 0, 0, 0, y, 0, 0, 0, 1 });
  public static Mat3 Rotate(float a) { float c = MathF.Cos(a), s = MathF.Sin(a); return new(new float[] { c, -s, 0, s, c, 0, 0, 0, 1 }); }
  public static Mat3 operator *(Mat3 a, Mat3 b) { var r = new float[9]; for (int i = 0; i < 3; i++) for (int j = 0; j < 3; j++) { float s = 0; for (int k = 0; k < 3; k++) s += a.M[i * 3 + k] * b.M[k * 3 + j]; r[i * 3 + j] = s; } return new(r); }
  public (float, float) Apply(float x, float y) => (M[0] * x + M[1] * y + M[2], M[3] * x + M[4] * y + M[5]); }
