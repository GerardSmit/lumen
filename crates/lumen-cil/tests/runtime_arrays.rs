//! Rectangular arrays with explicit bounds, including headers larger than 255 bytes.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::metadata::{assembly::parse_method_sig, SigType};
use std::time::Duration;

#[test]
fn temporary_owners_survive_until_their_struct_contents_are_copied() {
    let Some(dll) = dotnet::build("cil-interior-copy", r#"
using System;
using System.Runtime.CompilerServices;
using System.Threading;

struct Cell {
    public int[] Buffer;
    public object Marker;
    public Cell(object marker, int[] buffer) { Marker = marker; Buffer = buffer; }
}
sealed class Owner {
    public Cell Payload;
    public Owner(int n) { Payload = new Cell(new object(), new int[] { n }); }
}
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Cell[] Row() => new Cell[] { new Cell(new object(), new int[] { 11 }) };
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Cell[,] Grid() {
        var result = new Cell[2, 3];
        result[1, 2] = new Cell(new object(), new int[] { 17 });
        return result;
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static Cell ReadObject() => new Owner(23).Payload;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Cell ReadRow() => Row()[0];
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Cell ReadGrid(int col, int row) => Grid()[row, col];

    // Arguments supplied in reverse order exercise non-contiguous source
    // registers. Materializing the operands must leave both arguments live.
    static object slot;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool Swap(object first, object second) {
        slot = first;
        if (Interlocked.CompareExchange(ref slot, second, first) != first) return false;
        GC.Collect();
        if (slot != second || first == second) return false;
        return Interlocked.Exchange(ref slot, first) == second && slot == first;
    }

    static int Main() {
        Cell a = ReadObject(), b = ReadRow(), c = ReadGrid(2, 1);
        GC.Collect();
        if (a.Buffer[0] != 23 || b.Buffer[0] != 11 || c.Buffer[0] != 17) return 1;
        if (a.Marker == null || b.Marker == null || c.Marker == null) return 2;
        if (!Swap(a.Marker, b.Marker) || !Swap(b.Marker, c.Marker)) return 3;
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}{}", run.stdout, run.stderr);
    }
}

#[test]
fn omitted_array_shape_is_independent_of_signature_length() {
    // static void F(int32[,,,,...]) with neither sizes nor lower bounds.
    let m = parse_method_sig(&[0, 1, 1, 0x14, 8, 32, 0, 0]).unwrap();
    assert!(matches!(&m.params[0], SigType::Array(_, shape) if shape.rank == 32));
    // Missing shape data and truncated compressed integers must still fail.
    assert!(parse_method_sig(&[0, 1, 1, 0x14, 8, 32, 0]).is_err());
    assert!(parse_method_sig(&[0, 1, 1, 0x14, 8, 32, 0, 1, 0x80]).is_err());
    assert!(parse_method_sig(&[0, 2, 1, 0x14, 8, 32, 0, 0]).is_err());
}

#[test]
fn bounded_arrays_keep_elements_and_references_at_their_declared_offsets() {
    let src = r#"
using System;
struct Tile { public string Key; public long Value; }
class Game {
    static T RoundTrip<T>(T value) {
        var a = new T[2, 3];
        a[1, 2] = value;
        return a[1, 2];
    }

    static ref T At<T>(T[] a, int n) => ref a[n];
    static ref T At<T>(T[,] a) => ref a[0, 0];
    static ref readonly T ReadOnly<T>(T[] a) => ref a[0];
    static int Main() {
        if (RoundTrip(42) != 42 || RoundTrip("tile") != "tile") return 1;
        var a = (Tile[,])Array.CreateInstance(typeof(Tile), new int[]{3, 64}, new int[]{-2, 11});
        if (a.GetLowerBound(0) != -2 || a.GetUpperBound(1) != 74 || a.Length != 192) return 2;
        a[-2, 11] = new Tile { Key = "first", Value = 17 };
        ref var last = ref a[0, 74];
        last.Key = "last";
        last.Value = 91;
        GC.Collect();
        if (a[0, 74].Key != "last" || last.Value != 91 || a[-2, 11].Value != 17) return 3;
        var b = (Tile[,])a.Clone();
        Array.Clear(a, -2, 1);
        if (a[-2, 11].Key != null || b[-2, 11].Key != "first" || a[0, 74].Key != "last") return 4;
        try { last.Value = a[-3, 11].Value; return 5; } catch (IndexOutOfRangeException) {}
        try { a[0, 75] = default; return 6; } catch (IndexOutOfRangeException) {}
        var numeric = new int[] { 10, 11, 12 };
        var copied = new int[3];
        Buffer.BlockCopy(numeric, 0, copied, 0, 12);
        if (copied[2] != 12) return 7;
        var grid = new Tile[DIMS];
        grid[AT].Key = "alive";
        GC.Collect();
        if (grid.Rank != 32 || grid.GetLength(31) != 64 || grid[AT].Key != "alive") return 8;
        object[] names = new string[] { "safe" };
        object[,] labels = new string[1, 1] { { "safe" } };
        if ((string)ReadOnly(names) != "safe") return 9;
        try { At(names, 0) = new object(); return 10; } catch (ArrayTypeMismatchException) {}
        try { At(labels) = new object(); return 11; } catch (ArrayTypeMismatchException) {}
        try { At(names, 1) = new object(); return 12; } catch (IndexOutOfRangeException) {}
        if ((string)names[0] != "safe" || (string)labels[0, 0] != "safe") return 13;
        At((string[,])labels) = "changed";
        if ((string)labels[0, 0] != "changed") return 14;
        return 0;
    }
}
"#
    .replace("DIMS", &format!("{}64", "1,".repeat(31)))
    .replace("AT", &format!("{}63", "0,".repeat(31)));
    let Some(dll) = dotnet::build("cil-runtime-arrays", &src) else { return };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn rva_initializers_and_saved_handles_respect_field_bounds_and_element_types() {
    let Some(dll) = dotnet::build("cil-rva-arrays", r#"
using System;
using System.Reflection;
using System.Runtime.CompilerServices;
enum Code : int { First = 11, Last = 66 }
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int[] Data() => new[] { 11, 22, 33, 44, 55, 66 };
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ReadOnlySpan<int> Table() => new int[] { 11, 22, 33, 44, 55, 66 };
    [MethodImpl(MethodImplOptions.NoInlining)]
    static RuntimeFieldHandle Handle() {
        var t = typeof(Program).Assembly.GetType("<PrivateImplementationDetails>");
        foreach (FieldInfo field in t.GetFields(BindingFlags.Static | BindingFlags.NonPublic | BindingFlags.Public))
            if ((field.Attributes & FieldAttributes.HasFieldRVA) != 0) return field.FieldHandle;
        throw new Exception("Missing initializer");
    }
    static int Main() {
        if (Data()[4] != 55 || Table()[5] != 66) return 1;
        var field = Handle();
        var prefix = new int[2];
        RuntimeHelpers.InitializeArray(prefix, field);
        if (prefix[0] != 11 || prefix[1] != 22) return 2;
        var tooLong = new int[7];
        tooLong[0] = 77;
        try { RuntimeHelpers.InitializeArray(tooLong, field); return 3; }
        catch (ArgumentException) {}
        if (tooLong[0] != 77 || tooLong[5] != 0) return 4;
        try { RuntimeHelpers.InitializeArray(null, default); return 5; }
        catch (ArgumentNullException) {}
        try { RuntimeHelpers.InitializeArray(prefix, default); return 6; }
        catch (ArgumentException) {}
        try { RuntimeHelpers.InitializeArray(new string[1], field); return 7; }
        catch (ArgumentException) {}
        try { RuntimeHelpers.InitializeArray(new DateTime[1], field); return 8; }
        catch (ArgumentException) {}
        var matrix = new Code[2, 3];
        RuntimeHelpers.InitializeArray(matrix, field);
        if (matrix[0,0] != Code.First || matrix[1,2] != Code.Last) return 9;
        var span = RuntimeHelpers.CreateSpan<int>(field);
        GC.Collect();
        if (span.Length != 6 || span[1] != 22 || span[4] != 55) return 10;
        if (RuntimeHelpers.CreateSpan<Code>(field)[5] != Code.Last) return 11;
        try { RuntimeHelpers.CreateSpan<int>(default); return 12; }
        catch (ArgumentException) {}
        try { RuntimeHelpers.CreateSpan<DateTime>(field); return 13; }
        catch (ArgumentException) {}
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}
