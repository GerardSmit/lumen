//! CLI call sites that cannot be expressed directly in C#.
#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use cildec::{OpCode, Operand};
use lumen_cil::metadata::IlBody;
use std::time::Duration;

// Each carrier emits a unique StandAloneSig. Keep its parameter list and
// change just the calling-convention byte in this private assembly copy.
fn signature(patch: &mut il::Fixture, carrier: &str, convention: u8) -> [u8; 4] {
    let body = IlBody::decode(&patch.asm, patch.method("Test", carrier)).unwrap().unwrap();
    let sig = body.insns.iter().find_map(|f| match f.instruction.operand {
        Operand::Sig(s) if f.instruction.opcode == OpCode::Calli => Some(s),
        _ => None,
    }).unwrap();
    let md = patch.asm.metadata();
    let row = md.tables().stand_alone_sig(sig.rid()).unwrap();
    let offset = patch.offset(md.blobs().get(row.signature).unwrap());
    assert_eq!(patch.image[offset], 0);
    patch.image[offset] = convention;
    sig.value().to_le_bytes()
}

fn run(patch: il::Fixture, name: &str) {
    let file = patch.save(name);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&file, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[test]
fn tail_calli_forwards_an_instance_and_roots_a_temporary_box() {
    let Some(dll) = dotnet::build("cil-instance-calli", r#"
using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;
interface IRead { int Read(); int Step(int depth); }
struct Packet : IRead {
    public int[] Buffer;
    public string Parent;
    [MethodImpl(MethodImplOptions.NoInlining)]
    public int Read() {
        GC.Collect();
        if (new StackFrame(1, false).GetMethod()?.Name != Parent) return -1;
        if (new StackTrace(false).FrameCount > 6) return -2;
        return ++Buffer[0];
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public int Step(int depth) => Read() + Read() + Read() + Read() + Read();
}
class Counter {
    public int[] Buffer;
    [MethodImpl(MethodImplOptions.NoInlining)]
    int Read() {
        GC.Collect();
        return new StackFrame(2, false).GetMethod()?.Name == "Main" ? Buffer[0] : -1;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public int Step(int depth) => Read() + Read() + Read() + Read() + Read();
}
unsafe class Test {
    static int Implicit(delegate* managed<int,int> f) => f(0);
    static int Explicit(delegate* managed<ref Packet,int,int> f, ref Packet p) => f(ref p, 0);
    static int Zero(delegate* managed<int> f) => f();
    static IRead Create() => new Packet { Buffer = new[] { 70 }, Parent = "Main" };
    static IRead ForChain() => new Packet { Buffer = new[] { 90 }, Parent = "Step" };
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Boxed(bool b) => Create().Read() + Create().Read() + Create().Read();
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Chain(IRead item) => ForChain().Step(16384) + ForChain().Step(16384) + ForChain().Step(16384);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Local(Packet p) => p.Read() + p.Read() + p.Read() + p.Read();
    static int Main(string[] args) {
        if (new Counter { Buffer = new[] { 19 } }.Step(16384) != 19) return 1;
        Packet p = new Packet { Buffer = new[] { 42 }, Parent = "Step" };
        if (p.Step(16384) != 43 || p.Buffer[0] != 43) return 2;
        if (Boxed(true) != 71) return 3;
        if (Chain(null) != 91) return 5;
        p.Parent = "Local";
        return Local(p) == 44 ? 0 : 4;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    let implicit = signature(&mut patch, "Implicit", 0x20);
    let explicit = signature(&mut patch, "Explicit", 0x60);
    let zero = signature(&mut patch, "Zero", 0x20);
    for (ty, sig) in [("Counter", implicit), ("Packet", explicit)] {
        // depth == 0 ? this.Read() : tail calli(this, depth - 1, &Step)
        let mut code = vec![0x03, 0x2c, 18, 0x02, 0x03, 0x17, 0x59, 0xfe, 0x06];
        code.extend(patch.token(ty, "Step"));
        code.extend([0xfe, 0x14, 0x29]);
        code.extend(sig);
        code.extend([0x2a, 0x02, 0x28]);
        code.extend(patch.token(ty, "Read"));
        code.push(0x2a);
        patch.replace(ty, "Step", &code);
    }
    // The box is created in this frame, then ldvirtftn resolves a method
    // needing an unboxed this. The pointer must survive the GC in Read.
    let mut boxed = vec![0x28];
    boxed.extend(patch.token("Test", "Create"));
    boxed.extend([0x25, 0xfe, 0x07]); // dup, ldvirtftn
    boxed.extend(patch.token("IRead", "Read"));
    boxed.extend([0xfe, 0x14, 0x29]);
    boxed.extend(zero);
    boxed.push(0x2a);
    patch.replace("Test", "Boxed", &boxed);
    // The first dispatch unboxes a temporary. Each subsequent recursive
    // call receives only a pointer, so it must inherit the original owner.
    let mut chain = vec![0x28];
    chain.extend(patch.token("Test", "ForChain"));
    chain.extend([0x10, 0, 0x02, 0x20]); // starg.s 0, ldarg.0, ldc.i4
    chain.extend(16384_i32.to_le_bytes());
    chain.extend([0x02, 0xfe, 0x07]); // ldarg.0, ldvirtftn
    chain.extend(patch.token("IRead", "Step"));
    chain.extend([0xfe, 0x14, 0x29]);
    chain.extend(implicit);
    chain.push(0x2a);
    patch.replace("Test", "Chain", &chain);
    // ldarga of a by-value parameter points into this frame. Keep the
    // ordinary call and its frame even though the same prefix was supplied.
    let mut local = vec![0x0f, 0, 0xfe, 0x06];
    local.extend(patch.token("Packet", "Read"));
    local.extend([0xfe, 0x14, 0x29]);
    local.extend(zero);
    local.push(0x2a);
    patch.replace("Test", "Local", &local);
    run(patch, "instance-calli");
}

#[test]
fn tail_calls_preserve_incoming_byrefs_and_readonly_ref_structs() {
    let Some(dll) = dotnet::build("cil-tail-byrefs", r#"
using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;
struct Counter {
    public int Value;
    [MethodImpl(MethodImplOptions.NoInlining)]
    int Finish() => ++Value;
    [MethodImpl(MethodImplOptions.NoInlining)]
    public int Step(int depth) => Finish() + Finish() + Finish() + Finish();
}
class Test {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Write(ref int value) => ++value;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Detect(ref int value) =>
        new StackFrame(1, false).GetMethod()?.Name == "Choose" ? value : -1;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Choose(ref int value, int local, bool incoming) =>
        Detect(ref value) + Detect(ref local) + Detect(ref value);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Borrow(ref int value, int depth) =>
        Write(ref value) + Write(ref value) + Write(ref value) + Write(ref value);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Read(Span<int> span) {
        GC.Collect();
        return new StackTrace(false).FrameCount <= 6 ? span[1] : -1;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int View(Span<int> span, int depth) =>
        span.Length + Read(span) + Read(span) + Read(span) + Read(span);
    static int Main() {
        Counter c = new Counter { Value = 27 };
        if (c.Step(16384) != 28 || c.Value != 28) return 1;
        int value = 33;
        if (Borrow(ref value, 16384) != 34 || value != 34) return 2;
        if (Choose(ref value, 66, false) != 66 || Choose(ref value, 66, true) != 34) return 4;
        return View(new int[] { 20, 39 }, 16384) == 39 ? 0 : 3;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    for (ty, step, leaf) in [("Counter", "Step", "Finish"), ("Test", "Borrow", "Write"), ("Test", "View", "Read")] {
        let mut code = Vec::new();
        if step == "View" {
            // Read span.Length through ldarga before forwarding the span.
            let body = IlBody::decode(&patch.asm, patch.method(ty, step)).unwrap().unwrap();
            let get_length = body.insns.iter().find_map(|f| match f.instruction.operand {
                Operand::Method(t) if f.instruction.opcode == OpCode::Call => Some(t),
                _ => None,
            }).unwrap();
            code.extend([0x0f, 0, 0x28]);
            code.extend(get_length.value().to_le_bytes());
            code.push(0x26);
        }
        code.extend([0x03, 0x2c, 12, 0x02, 0x03, 0x17, 0x59, 0xfe, 0x14, 0x28]);
        code.extend(patch.token(ty, step));
        code.extend([0x2a, 0x02, 0x28]);
        code.extend(patch.token(ty, leaf));
        code.push(0x2a);
        patch.replace(ty, step, &code);
    }
    // At the join, one edge loads an incoming byref and the other takes
    // the address of a local argument home. Keep the frame on both paths.
    let mut choose = vec![0x04, 0x2d, 4, 0x0f, 1, 0x2b, 1, 0x02, 0xfe, 0x14, 0x28];
    choose.extend(patch.token("Test", "Detect"));
    choose.push(0x2a);
    patch.replace("Test", "Choose", &choose);
    run(patch, "tail-byrefs");
}

#[test]
fn calli_converts_to_declared_widths_and_can_retire_unused_local_storage() {
    let Some(dll) = dotnet::build("cil-calli-convert", r#"
using System;
using System.Diagnostics;
using System.Runtime.CompilerServices;
unsafe class Test {
    static double FloatSig(delegate* managed<float,double> f) => f(0);
    static long IntSig(delegate* managed<int,long> f) => f(0);
    static int EmptySig(delegate* managed<int> f) => f();
    [MethodImpl(MethodImplOptions.NoInlining)]
    static double FromFloat(float n) => n;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static long FromInt(int n) => n;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Leaf() => new StackFrame(1, false).GetMethod()?.Name == "Main" ? 7 : -1;
    static double Float(double n) => FromFloat((float)n) + FromFloat((float)n) + FromFloat((float)n);
    static long Integer(nint n) => FromInt((int)n) + FromInt((int)n) + FromInt((int)n);
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Empty(int n) => Leaf() + Leaf() + Leaf() + Leaf() + n;
    static int Main() {
        if (Float(16777217d) != 16777216d) return 1;
        if (Integer(unchecked((nint)0x100000007L)) != 7L) return 2;
        return Empty(32) == 7 ? 0 : 3;
    }
}
"#) else { return };
    let mut patch = il::Fixture::new(&dll);
    for (name, carrier, target, tail) in [
        ("Float", "FloatSig", "FromFloat", true),
        ("Integer", "IntSig", "FromInt", false),
        ("Empty", "EmptySig", "Leaf", true),
    ] {
        let sig = signature(&mut patch, carrier, 0);
        let mut code = vec![0x02];
        if name == "Empty" {
            code.extend([0xe0, 0xfe, 0x0f, 0x26]); // conv.u, localloc, pop
        }
        code.extend([0xfe, 0x06]);
        code.extend(patch.token("Test", target));
        if tail {
            code.extend([0xfe, 0x14]);
        }
        code.push(0x29);
        code.extend(sig);
        code.push(0x2a);
        patch.replace("Test", name, &code);
    }
    run(patch, "calli-convert");
}
