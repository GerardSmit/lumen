using System;
using System.Collections.Generic;
using System.Linq;
using System.Numerics;
using System.Threading.Tasks;

public static class Probes
{
    public static double multiply_add(double x, double y) => x * y + y;
    public static double divide(double x, double y) => x / 2.0 + y;
    public static double loop(double x, double y)
    {
        double s = 0;
        while (y > 0) { s += x; y -= 1; }
        return s;
    }

    static double Twice(double n) => 2 * n;
    public static double helper(double x, double y) => Twice(x) + y;
    public static double recursion(double x, double y) => y <= 0 ? x : y + recursion(x, y - 1);
    public static double logical_and(double x, double y) => x > 0 && y > 0 ? 1.0 : 0.0;
    public static double absolute(double x, double y) => Math.Abs(x);
    public static double strings(double x, double y) => (x > 0 ? "abc" : "z").Length;
    public static double unicode(double x, double y) => (x > 0 ? "😀\0é" : "").Length;
    static int get_Length(string value) => value.Length + 1;
    public static double fake_length(double x, double y) => get_Length(x > 0 ? "abc" : "z");
    public static double lone_surrogate(double x, double y) => (x > 0 ? "\uD800" : "z").Length;
    public static double arrays(double x, double y)
    {
        var a = new[] { x, y };
        a[0] += a[1];
        return a[0];
    }
    public static double list_window(double x, double y)
    {
        var items = new List<double>();
        items.Add(x);
        int first = items.Count;
        var alias = items;
        alias.Add(y);
        items[1] = items[1] - items[0];
        return first + 10.0 * items.Count + alias[1];
    }
    public static double list_sum(double x, double y)
    {
        var items = new List<double>();
        double start = items.Sum();
        items.Add(x);
        items.Add(y);
        double mean = items.Average();
        items.Add(x - y);
        return start + items.Sum() + 2.0 * mean;
    }
    public static double list_order(double x, double y)
    {
        var items = new List<double> { 1.0e20, x, -1.0e20, y };
        return items.Sum();
    }
    public static double read_spare_slot(double x, double y)
    {
        var items = new List<double> { x };
        double first = items[1];
        items.Add(y);
        return first;
    }
    public static double wrong_list(double x, double y)
    {
        var items = new List<int> { 1 };
        return x + items[0];
    }
    public static double list_remove(double x, double y)
    {
        var items = new List<double> { x, y };
        items.RemoveAt(0);
        return items[0];
    }
    public static double empty_average(double x, double y) => new List<double>().Average();
    [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
    static double Sum(List<double> unused) => 12;
    public static double user_sum(double x, double y) => Sum(new List<double> { x, y }) + x;

    public static double number_map(double x, double y)
    {
        var map = new Dictionary<double, double>();
        map[x] = y;
        map[y] = x;
        map[x] = x - y;
        return map[x] + 2.0 * map[y] + map.Count;
    }
    public static double number_has(double x, double y)
    {
        var map = new Dictionary<double, double>();
        map[0] = y;
        map[x] = x + y;
        return map.ContainsKey(y) ? 5.0 : 2.0;
    }
    public static double wrong_key(double x, double y)
    {
        var map = new Dictionary<int, double>();
        map[0] = y;
        return map[0] + x;
    }
    public static double duplicate_add(double x, double y)
    {
        var map = new Dictionary<double, double>();
        map.Add(x, y);
        map.Add(x, x);
        return map.Count;
    }
    public static double sized_dictionary(double x, double y)
    {
        var map = new Dictionary<double, double>(10);
        map[x] = y;
        return map[x] + x;
    }
    // Matched scalar control, dynamic bounds, and a negative type witness
    // for the private managed ABI fixture.
    public static double sum(double x, double y) => x + y;
    public static async Task<double> async_wait(Task<double> gate) => await gate + 1.0;
    public static async Task<double> async_effect(Task<double> gate) {
        double n = await gate;
        Console.WriteLine(n);
        return n + 1.0;
    }
    public static void CheckAwait() {
        var gate = new TaskCompletionSource<double>();
        var task = async_wait(gate.Task);
        Console.WriteLine(task.IsCompleted ? -1 : 1);
        gate.SetResult(2.0);
        Console.WriteLine(task.Result);
    }
    public static double indexed(double x, double y, int index) => new[] { x, y }[index];
    public static double wrong_array(int x, int y) => new[] { x, y }[0];

    public static double closure(double x, double y)
    {
        Func<double, double> add = n => x + n;
        return add(y);
    }
    sealed class Box { public double Value; }
    public static double allocation(double x, double y)
    {
        var box = new Box { Value = x };
        box.Value += y;
        return box.Value;
    }
    // A user constructor cannot be replaced with a zeroed record.
    sealed class NonEmpty { public double Value; public NonEmpty() { Value = 9; } }
    public static double custom_ctor(double x, double y) => new NonEmpty().Value + x + y;
    sealed class Finalized { public double Value; ~Finalized() { Value = 0; } }
    public static double finalizable(double x, double y) => new Finalized { Value = x }.Value + y;
    sealed class Narrow { public int Value; }
    public static double narrow_field(double x, double y) => new Narrow { Value = 1 }.Value + x;
    public static double exceptions(double x, double y)
    {
        try
        {
            if (x < 0) throw new ArgumentException();
            return x;
        }
        catch (ArgumentException) { return y; }
    }
    public static double wrong_exception(double x, double y) {
        try {
            if (x < 0) throw new InvalidOperationException();
            return x;
        }
        catch (ArgumentException) { return y; }
    }
    interface IAdder { double Add(double x, double y); }
    sealed class Adder : IAdder { public double Add(double x, double y) => x + y; }
    static double Call(IAdder a, double x, double y) => a.Add(x, y);
    public static double dispatch(double x, double y) => Call(new Adder(), x, y);
    sealed class Difference : IAdder {
        public double Add(double x, double y) => 99;
        double IAdder.Add(double x, double y) => x - y;
    }
    public static double dispatch_difference(double x, double y) => Call(new Difference(), x, y);
    sealed class Active : IAdder {
        public double Value;
        public Active() { Value = 1.0; }
        public double Add(double x, double y) => Value + x + y;
    }
    public static double dispatch_init(double x, double y) => Call(new Active(), x, y);
    static double Flip(IAdder a, double x, double y) => a.Add(y, x);
    public static double dispatch_flip(double x, double y) => Flip(new Difference(), x, y);
    public static double delegate_pair(double x, double y) {
        Func<double, double> f = z => x + y + z;
        return f(y);
    }
    static T Id<T>(T x) => x;
    public static double generic(double x, double y) => Id(x);
    static class Closed<T> {
        public static T Pick<TMarker>(T x, T y) where TMarker : struct => x;
    }
    // Same MethodDef, two distinct closed instantiations and a generic owner.
    public static double generic_type(double x, double y) =>
        Closed<double>.Pick<int>(x, y) + Closed<double>.Pick<long>(y, x);
    static double Phantom<T>(double x) => x;
    public static double reference_marker(double x, double y) => Phantom<string>(x);
    public static float vector(float x, float y)
    {
        var v = new Vector2(x, y);
        return Vector2.Dot(v, v);
    }
    struct Pair { public double X, Y; }
    public static double struct_copy(double x, double y)
    {
        var a = new Pair { X = x, Y = y };
        var b = a;
        b.X += a.Y;
        return b.X;
    }
    public static int signed_shift(int x, int y) => x >> y;
}

// Numeric static fields need an initialization guard even without a heap.
public static class PreciseCounter
{
    static double total;
    static PreciseCounter() { total = 4.0; }
    public static double GuardAdd(double x) { total += x; return total; }
    public static double GuardRead(double x) => total + x;
}

public static class BrokenCounter
{
    static BrokenCounter() { throw null; }
    public static double GuardBroken(double x) => x;
}

public static class LazyCounter
{
    static double total = 9.0;
    public static double BeforeField(double x) => x;
    public static double GuardField(double x) => total + x;
}
