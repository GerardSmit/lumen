//! A tail transfer must keep the updated argument, including every counted
//! field, after the departing frame disappears.
#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use std::time::Duration;

#[test]
fn tail_prefix_replaces_a_managed_frame_and_keeps_struct_fields_rooted() {
    let Some(dll) = dotnet::build("cil-tail-prefix", r#"
using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;
struct Packet { public int[] Buffer; }
class Test {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Check(Packet p) {
        GC.Collect();
        if (new StackFrame(false).GetMethod()?.Name != "Check") return 2;
        if (new StackFrame(1, false).GetMethod()?.Name != "Loop") return 3;
        var frames = new StackTrace(false);
        if (frames.FrameCount > 6 || frames.GetFrame(2)?.GetMethod()?.Name != "Main") return 4;
        if (new StackTrace(2, false).GetFrame(0)?.GetMethod()?.Name != "Main") return 5;
        try { Throw(); }
        catch (InvalidOperationException e) {
            var caught = new StackTrace(e);
            if (caught.GetFrame(0)?.GetMethod()?.Name != "Throw" || caught.GetFrame(1)?.GetMethod()?.Name != "Check") return 6;
        }
        return p.Buffer[0] == 17 ? 0 : 7;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Throw() => throw new InvalidOperationException();
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Loop(Packet p, int n) {
        return Check(p) + Check(p) + Check(p) + n;
    }
    static int Main() => Loop(new Packet { Buffer = new[] { 17 } }, 16384);
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    // Both branches return directly. Only the recursive one carries tail.
    let mut code = vec![0x03, 0x2c, 12, 0x02, 0x03, 0x17, 0x59, 0xfe, 0x14, 0x28];
    code.extend_from_slice(&patch.token("Test", "Loop"));
    code.extend_from_slice(&[0x2a, 0x02, 0x28]);
    code.extend_from_slice(&patch.token("Test", "Check"));
    code.push(0x2a);
    patch.replace("Test", "Loop", &code);
    let file = patch.save("tail");
    for &mode in dotnet::MODES {
        let run = dotnet::run(&file, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn generic_tail_forwarding_keeps_constant_depth_and_respects_frame_requirements() {
    let Some(dll) = dotnet::build("cil-generic-tail", r#"
using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;
class Shared<T> {
    public int Forward(T value) => Leaf(value);
    [MethodImpl(MethodImplOptions.NoInlining)]
    int Leaf(T value) => new StackTrace(false).FrameCount;
}
class Test {
    static int Depth<T>(T value, int n) {
        if (n == 0) return new StackTrace(false).FrameCount;
        return Depth(value, n - 1);
    }
    static int Start<T>(T value, int n) => Depth(value, n);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Keep<T>(T value, int n) => Depth(value, n);
    static int Forward<T>(T value) => Leaf(value);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static bool IsLeaf() => new StackFrame(1, false).GetMethod()?.Name == "Leaf";
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Leaf<T>(T value) => IsLeaf() ? new StackTrace(false).FrameCount : -1;
    static int Ordinary(int n) {
        if (n == 0) return new StackTrace(false).FrameCount;
        return Ordinary(n - 1);
    }
    static int Main() {
        int depth = Start("abc", 10000);
        if (depth > 4 || depth != Start(12, 10000)) return 1;
        if (Keep("abc", 10000) != depth + 1) return 2;
        if (Ordinary(10000) != depth) return 3;
        if (Forward("abc") != depth) return 4;
        if (new Shared<string>().Forward("abc") != depth) return 5;
        if (new Shared<object>().Forward(new object()) != depth) return 6;
        if (new Shared<int>().Forward(45) != depth) return 7;
        return 0;
    }
}
"#) else { return };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn tail_virtual_and_indirect_calls_preserve_the_receiver_and_return_bits() {
    use cildec::{OpCode, Operand};
    use lumen_cil::metadata::IlBody;

    let Some(dll) = dotnet::build("cil-tail-dispatch", r#"
using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;
interface IRead { uint Read(); }
struct Packet : IRead {
    public int[] Buffer;
    [MethodImpl(MethodImplOptions.NoInlining)]
    public uint Read() {
        GC.Collect();
        if (new StackFrame(1, false).GetMethod()?.Name != "Main") return 2;
        return (uint)Buffer[0];
    }
}
unsafe class Test {
    static IRead Create() => new Packet { Buffer = new[] { -1 } };
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Boxed() => (int)(Create().Read() + Create().Read());
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Read(int n) =>
        new StackFrame(1, false).GetMethod()?.Name == "Main" ? n : 0;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Indirect(int n) {
        delegate* managed<int,int> f = &Read;
        return f(n) + f(n);
    }
    static int Main() {
        if (Boxed() != -1) return 1;
        return Indirect(71) == 71 ? 0 : 2;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    // The box is created inside the departing frame. After the interface
    // dispatch only the outgoing argument storage roots it during GC.
    let mut boxed = vec![0x28];
    boxed.extend(patch.token("Test", "Create"));
    boxed.extend([0xfe, 0x14, 0x6f]);
    boxed.extend(patch.token("IRead", "Read"));
    boxed.push(0x2a);
    patch.replace("Test", "Boxed", &boxed);
    let body = IlBody::decode(&patch.asm, patch.method("Test", "Indirect")).unwrap().unwrap();
    let call = body.insns.iter().find(|f| f.instruction.opcode == OpCode::Calli).unwrap();
    let Operand::Sig(sig) = call.instruction.operand else { panic!("calli signature") };
    let mut indirect = vec![0x02, 0xfe, 0x06];
    indirect.extend(patch.token("Test", "Read"));
    indirect.extend([0xfe, 0x14, 0x29]);
    indirect.extend(sig.value().to_le_bytes());
    indirect.push(0x2a);
    patch.replace("Test", "Indirect", &indirect);
    let file = patch.save("tail-dispatch");
    for &mode in dotnet::MODES {
        let run = dotnet::run(&file, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn jmp_transfers_owned_value_arguments_and_struct_results() {
    let Some(dll) = dotnet::build("cil-jumps", r#"
using System;
using System.Runtime.CompilerServices;
struct Position { public int X; public string Label; }
class Test {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Advance(ref Position p) {
        p.X++;
        if (p.Label == null) p.Label = new string('p', 9);
        if ((p.X & 127) == 0) GC.Collect();
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static Position Loop(Position p, int n) {
        Advance(ref p);
        Advance(ref p);
        Advance(ref p);
        Advance(ref p);
        return p;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Make() {
        var a = new int[] { 117 };
        return ref a[0];
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Start(ref int x) {
        GC.Collect(); GC.Collect(); GC.Collect();
        return ref x;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Middle(ref int x) {
        GC.Collect();
        return ref x;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static ref int Last(ref int x) {
        GC.Collect();
        x++;
        return ref x;
    }
    static int Main() {
        var original = new Position { X = 5 };
        var final = Loop(original, 4096);
        if (original.X != 5 || original.Label != null) return 1;
        if (final.X != 4101 || final.Label.Length != 9) return 2;
        int originalValue = 11;
        ref int result = ref Start(ref originalValue);
        GC.Collect();
        if (originalValue != 11 || result != 118) return 3;
        result += 5;
        GC.Collect();
        if (result != 123) return 4;
        return 0;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    // ldarg.1 / brfalse.s done / ldarga.s 0 / call Advance
    // ldarg.1 / ldc.i4.1 / sub / starg.s 1 / jmp Loop / done: ldarg.0 / ret
    let mut code = vec![0x03, 0x2c, 17, 0x0f, 0x00, 0x28];
    code.extend_from_slice(&patch.token("Test", "Advance"));
    code.extend_from_slice(&[0x03, 0x17, 0x59, 0x10, 0x01, 0x27]);
    code.extend_from_slice(&patch.token("Test", "Loop"));
    code.extend_from_slice(&[0x02, 0x2a]);
    patch.replace("Test", "Loop", &code);
    // call Make / starg.s 0 / jmp Middle. The temporary array is
    // owned by a pin. No ordinary caller has seen the new address.
    let mut start = vec![0x28];
    start.extend_from_slice(&patch.token("Test", "Make"));
    start.extend_from_slice(&[0x10, 0x00, 0x27]);
    start.extend_from_slice(&patch.token("Test", "Middle"));
    patch.replace("Test", "Start", &start);
    let mut middle = vec![0x27];
    middle.extend_from_slice(&patch.token("Test", "Last"));
    patch.replace("Test", "Middle", &middle);
    let file = patch.save("jumps");
    for &mode in dotnet::MODES {
        let run = dotnet::run(&file, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn replacing_a_frame_preserves_reference_arguments_collections_and_exception_search() {
    let Some(dll) = dotnet::build("cil-mutual-tail", r#"
using System;
using System.Runtime.CompilerServices;
class Test {
    static int calls;
    static readonly Exception signal = new Exception("end");
    static T Left<T>(T first, T second, int n) where T : class {
        if (n == 0) return first;
        if (n == -1) throw signal;
        return Right(second, first, n > 0 ? n - 1 : n + 1, 17, 33);
    }
    static T Right<T>(T left, T right, int n, int a, int b) where T : class {
        if (a + b != 50) throw new Exception("extra arguments");
        if ((n & 255) == 0) { calls++; GC.Collect(); }
        return Left(left, right, n > 0 ? n - 1 : (n < -1 ? n + 1 : n));
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static T Middle<T>(T left, T right, int n) where T : class {
        try { return Left(left, right, n); }
        finally { calls += 100; }
    }
    static int Main() {
        var a = new int[] { 1 };
        var b = new int[] { 2 };
        if (Middle(a, b, 1025) != b || calls != 105) return 1;
        if (Middle(a, b, 1024) != a || calls != 205) return 2;
        try { Middle(a, b, -64); return 3; }
        catch (Exception e) { if (e != signal || calls != 305) return 4; }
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
