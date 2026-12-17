// Run discovery on CoreCLR. Feed Lumen ordinary calls to the original xUnit
// assembly, including every InlineData and MemberData row, without reflection.
using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using Xunit;
using Xunit.Sdk;

static class Discover
{
    static string Literal(object value, Type target)
    {
        if (value is ValueTuple<byte, byte, byte, byte> t && target == value.GetType())
            return $"((byte){t.Item1}, (byte){t.Item2}, (byte){t.Item3}, (byte){t.Item4})";

        // xUnit converts attribute data to the declared parameter type.
        return Convert.ChangeType(value, target, CultureInfo.InvariantCulture) switch
        {
            float x when float.IsNaN(x) => "float.NaN",
            float x when float.IsInfinity(x) => x < 0 ? "float.NegativeInfinity" : "float.PositiveInfinity",
            float x => x.ToString("R", CultureInfo.InvariantCulture) + "f",
            double x when double.IsNaN(x) => "double.NaN",
            double x when double.IsInfinity(x) => x < 0 ? "double.NegativeInfinity" : "double.PositiveInfinity",
            double x => x.ToString("R", CultureInfo.InvariantCulture) + "d",
            byte x => $"(byte){x}",
            sbyte x => $"(sbyte){x}",
            ushort x => $"(ushort){x}",
            short x => $"(short){x}",
            int x => $"{x}",
            uint x => $"{x}u",
            long x => $"{x}L",
            ulong x => $"{x}UL",
            _ => throw new NotSupportedException(target.FullName)
        };
    }

    static void Main(string[] args)
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
        // The driver and discovery tool reference the same upstream binary.
        // Load it only here, never on a Lumen test path.
        var assembly = Assembly.LoadFrom(args[1]);
        using var calls = new StreamWriter(args[0]);
        foreach (var t in assembly.GetExportedTypes().OrderBy(t => t.FullName, StringComparer.Ordinal))
        foreach (var m in t.GetMethods().OrderBy(m => m.Name, StringComparer.Ordinal))
        {
            var fact = m.GetCustomAttribute<FactAttribute>();
            if (fact == null) continue;
            // The generated call must preserve xUnit's fixture lifetime.
            // Report unsupported fixtures instead of silently omitting rows.
            if (m.ContainsGenericParameters || m.ReturnType != typeof(void) || fact.Skip != null ||
                (!m.IsStatic && (t.IsAbstract || t.GetConstructor(Type.EmptyTypes) == null ||
                    typeof(IDisposable).IsAssignableFrom(t) || typeof(IAsyncLifetime).IsAssignableFrom(t))))
                throw new NotSupportedException($"Check eligibility of {t.FullName}.{m.Name}");
            var param = m.GetParameters();
            var data = m.GetCustomAttributes<DataAttribute>().SelectMany(a => a.GetData(m)).ToList();
            if (fact is not TheoryAttribute && param.Length == 0) data.Add(Array.Empty<object>());
            if (data.Count == 0) throw new InvalidDataException($"No data for {m.Name}");
            for (int i = 0; i < data.Count; i++)
            {
                if (param.Length != data[i].Length) throw new InvalidDataException(m.Name);
                var name = t.FullName.Replace('+', '.');
                var receiver = m.IsStatic ? name : $"new {name}()";
                var values = string.Join(", ", data[i].Select((item, p) => Literal(item, param[p].ParameterType)));
                calls.WriteLine($"{t.FullName}\t{m.Name}\t{i}\t{receiver}.{m.Name}({values});");
            }
        }
    }
}
