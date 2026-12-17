//! Numeric aggregate regressions. Check both the generated code and the
//! behavior of the C# caller, including arguments and returned structures.
#[path = "support/dotnet.rs"]
mod dotnet;

use lumen_cil::{extops, metadata::Universe, translate::translate, Runtime};
#[cfg(feature = "llvm")]
use lumen_codegen::llvm::Optimization;
#[cfg(feature = "llvm")]
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::Op;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

const MOTION: &str = r#"
using System;
using System.Numerics;
using System.Runtime.CompilerServices;

class Motion {
    struct Words { public uint X, Y, Z; }
    struct Number { public float Value; }
    struct Wide { public double X, Y; }
    struct WordPair { public ulong A, B; }

    static uint FloatBits(float x) => Unsafe.BitCast<float, uint>(x);
    static uint VectorBits(float x, float y, float z) {
        Words bits = Unsafe.BitCast<Vector3, Words>(new Vector3(x, y, z));
        return bits.X ^ bits.Y ^ bits.Z;
    }
    static float Restore(uint x, uint y, uint z) {
        Vector3 p = Unsafe.BitCast<Words, Vector3>(new Words { X = x, Y = y, Z = z });
        return p.X + p.Y + p.Z;
    }
    static uint WordSlot(uint x) {
        Number n = Unsafe.BitCast<uint, Number>(x);
        return Unsafe.BitCast<Number, uint>(n);
    }
    static uint WordLoop(uint word, int steps) {
        for (int i = 0; i < steps; i++) {
            Number item = Unsafe.BitCast<uint, Number>(word);
            word = Unsafe.BitCast<Number, uint>(item) ^ 0x80000000u;
        }
        return word;
    }
    static ulong WordMix(ulong word, int steps) {
        for (int i = 0; i < steps; i++) {
            LongNumber bits = Unsafe.BitCast<ulong, LongNumber>(word);
            word = Unsafe.BitCast<LongNumber, ulong>(bits);
            if ((word & 1) != 0) word = (word >> 1) ^ 0x8000000000000000ul;
            else word >>= 1;
        }
        return word;
    }
    struct LongNumber { public double Value; }
    static ulong Shifts(ulong x, int n) => (x << n) ^ (x >> n) ^ (ulong)((long)x >> n);
    static uint Shifts32(uint x, int n) => (x << n) ^ (x >> n) ^ (uint)((int)x >> n);
    static ulong WideBits(double x, double y) {
        WordPair bits = Unsafe.BitCast<Wide, WordPair>(new Wide { X = x, Y = y });
        return bits.A ^ bits.B;
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static Words Project(Vector3 p) => Unsafe.BitCast<Vector3, Words>(p);
    static uint ViaCall(float x) => Project(new Vector3(x, 2, 3)).X;
    // The total size matches, but the field boundaries differ.
    static ulong NarrowPair(float a, float b) => Unsafe.BitCast<Vector2, ulong>(new Vector2(a, b));

    struct Body { public Vector3 Position, Velocity; public float Floor, Restitution; }

    [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
    static Vector3 Advance(Vector3 p, Vector3 velocity, float dt) => p + velocity * dt;
    static void Tick(ref Body body, float dt, int steps) {
        for (int step = 0; step < steps; ++step) {
            body.Position = Advance(body.Position, body.Velocity, dt);
            if (body.Position.Y < body.Floor && body.Velocity.Y < 0) {
                body.Position.Y = body.Floor;
                body.Velocity.Y = -body.Velocity.Y * body.Restitution;
            }
        }
    }

    record Sample(float Weight, Vector3 Position);

    class Delta {
        public readonly float DX, DY;
        public Delta(float x, float y) { DX = x; DY = y; }
        public float Next { get { effects++; return DX + DY; } }
        public virtual float Virtual() => DY;
    }

    class Event {
        public readonly float Value;
        public Event(float x) { Value = x; effects++; }
    }

    static int effects;
    static float ReadSample(float x) {
        var s = new Sample(3, new Vector3(x, 2, 4));
        var pos = s.Position;
        pos.X += 1;
        return s.Weight * s.Position.X + pos.X;
    }
    static float ReadDelta(float x) {
        var d = new Delta(x, 3);
        return d.DX - d.DY;
    }
    static float SideEffect(float x) => new Delta(x, 6).Next;
    static float Nontrivial(float x) => new Event(x).Value;
    static float Dispatch(float x) => new Delta(2, x).Virtual();
    static float PublishSample(float x) {
        var s = new Sample(x, Vector3.Zero);
        published = s;
        return s.Weight;
    }

    static float Private(float x) {
        object saved = new Vector3(x, 2, 4);
        return ((Vector3)saved).X + ((Vector3)saved).Z;
    }

    [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
    static void Change(ref Vector3 original) { original.X = -41; }

    static float Snapshot(float x) {
        var original = new Vector3(x, 2, 4);
        object saved = original;
        Change(ref original);
        var a = (Vector3)saved;
        a.X += original.X;
        return a.X + ((Vector3)saved).X;
    }

    static object? published;
    static float Publish(float x) {
        object saved = new Vector3(x, 2, 4);
        published = saved;
        return ((Vector3)saved).X;
    }

    static float Retag(float x) {
        object saved = new Vector3(x, 2, 4);
        return ((Vector2)saved).X;
    }

    static float ReadTemporary(float x) {
        // The two unbox forms have different lifetime requirements.
        // A field read may use the private value but a published object
        // must still observe the original box and its exact type.
        object saved = new Vector3(x, 2, 4);
        var copy = (Vector3)saved;
        copy.Z += x;
        return copy.Z + ((Vector3)saved).Z;
    }

    static float DefaultPosition(object? other, float x) {
        if (other == null)
            other = new Vector3(x, 2, 4);
        return ((Vector3)other).X;
    }
    static float Coalesce(object? other, float x) =>
        ((Vector3)(other ?? new Vector3(x, 2, 4))).Z;

    static float UseAfterJoin(object? other, float x) {
        if (other == null)
            other = new Vector3(x, 2, 4);
        float result = ((Vector3)other).X;
        published = other;
        return result;
    }

    static float Choose(float x, bool replace, object other) {
        object saved = new Vector3(x, 2, 4);
        if (replace) saved = other;
        return ((Vector3)saved).X;
    }

    static float Spin(float x, float y) {
        var q = new Quaternion(new Vector3(0, 0, 1), 0);
        return Vector3.Transform(new Vector3(x, y, 7), q).X;
    }

    static float Shift(float x, float y, float z) {
        var world = Matrix4x4.CreateTranslation(3, 5, 7);
        return Vector3.Transform(new Vector3(x, y, z), world).Y;
    }

    static Matrix3x2 AffinePose(Vector2 scale, Vector2 center, Vector2 offset) =>
        Matrix3x2.CreateScale(scale, center) * Matrix3x2.CreateTranslation(offset);
    static Vector2 Point2(Vector2 p, Matrix3x2 m) => Vector2.Transform(p, m);
    static Vector2 Normal2(Vector2 p, Matrix3x2 m) => Vector2.TransformNormal(p, m);
    static Matrix3x2 AffineProduct(Matrix3x2 a, Matrix3x2 b) => a * b;
    static Matrix3x2 AffineBlend(Matrix3x2 a, Matrix3x2 b, float t) => Matrix3x2.Lerp(a, b, t);
    static bool Inverse(ref Matrix3x2 m) => Matrix3x2.Invert(m, out m);
    static float Area(Matrix3x2 m) => m.GetDeterminant();
    static Matrix4x4 FromAffine(Matrix3x2 m) => new Matrix4x4(m);
    static bool Affine(Matrix3x2 m, float a, float b, float c, float d, float e, float f) =>
        m.M11 == a && m.M12 == b && m.M21 == c && m.M22 == d && m.M31 == e && m.M32 == f;
    static int AffineTransforms() {
        var p = new Vector2(2, 4);
        var pose = AffinePose(new Vector2(2, 3), new Vector2(5, 7), new Vector2(4, -3));
        if (!Affine(pose, 2, 0, 0, 3, -1, -17) || Area(pose) != 6) return 70;
        var point = Point2(p, pose);
        if (point.X != 3 || point.Y != -5) return 71;
        pose.Translation = new Vector2(float.NaN, float.PositiveInfinity);
        var normal = Normal2(p, pose);
        if (normal.X != 4 || normal.Y != 12 || !float.IsNaN(pose.Translation.X)) return 72;
        var a = new Matrix3x2(1, 2, 3, 4, 5, 6);
        var b = new Matrix3x2(7, 8, 9, 10, 11, 12);
        if (!Affine(AffineProduct(a, b), 25, 28, 57, 64, 100, 112)) return 73;
        if (!Affine(AffineBlend(a, b, .25f), 2.5f, 3.5f, 4.5f, 5.5f, 6.5f, 7.5f)) return 74;
        if (!Affine(a * 3 - a + -a, 1, 2, 3, 4, 5, 6)) return 75;
        var m = FromAffine(a);
        if (m.M11 != 1 || m.M12 != 2 || m.M21 != 3 || m.M22 != 4 ||
            m.M33 != 1 || m.M44 != 1 || !V(m.Translation, 5, 6, 0) || m.M14 != 0 || m.M31 != 0) return 76;
        var inv = new Matrix3x2(2, 0, 0, 4, 6, 8);
        if (!Inverse(ref inv) || !Affine(inv, .5f, 0, 0, .25f, -3, -2)) return 77;
        if (BitConverter.SingleToInt32Bits(inv.M12) != int.MinValue) return 78;
        var singular = new Matrix3x2(1, 2, 2, 4, 5, 6);
        if (Inverse(ref singular) || !float.IsNaN(singular.M11) || !float.IsNaN(singular.M32)) return 79;
        var bad = Matrix3x2.Identity;
        bad.M11 = float.NaN;
        if (!Inverse(ref bad) || !float.IsNaN(bad.M22)) return 80;
        var basis = AffineProduct(a, pose);
        if (basis.M11 != 2 || basis.M22 != 12 || !float.IsNaN(basis.M31)) return 81;
        if (!Affine(Matrix3x2.CreateScale(3, p), 3, 0, 0, 3, -4, -8)) return 82;
        return 0;
    }

    static Quaternion Compose(Quaternion a, Quaternion b) => a * b;
    static Vector3 Position(Vector3 p, Matrix4x4 m) => Vector3.Transform(p, m);
    static Vector3 Direction(Vector3 p, Matrix4x4 m) => Vector3.TransformNormal(p, m);
    static Vector4 Rotate(Vector4 p, Quaternion q) => Vector4.Transform(p, q);
    static Matrix4x4 Orbit(Matrix4x4 m, Quaternion q) => Matrix4x4.Transform(m, q);
    static Quaternion Blend(Quaternion a, Quaternion b, float t) => Quaternion.Lerp(a, b, t);
    static Quaternion Quotient(Quaternion a, Quaternion b) => a / b;
    static Matrix4x4 Pose(Vector3 scale, Quaternion q, Vector3 position) {
        var m = Matrix4x4.CreateScale(scale) * Matrix4x4.CreateFromQuaternion(q);
        m.Translation = position;
        return m;
    }
    // Has a different algorithm and must remain a managed call.
    static Quaternion Spherical(Quaternion a, Quaternion b, float t) => Quaternion.Slerp(a, b, t);

    static bool Q(Quaternion q, float x, float y, float z, float w) =>
        q.X == x && q.Y == y && q.Z == z && q.W == w;
    static bool V(Vector3 p, float x, float y, float z) =>
        p.X == x && p.Y == y && p.Z == z;
    static bool Four(Vector4 p, float x, float y, float z, float w) =>
        p.X == x && p.Y == y && p.Z == z && p.W == w;

    static int Rotations() {
        var a = new Quaternion(1, 2, 3, 4);
        var b = new Quaternion(5, 6, 7, 8);
        if (!Q(Compose(a, b), 24, 48, 48, -6)) return 1;
        if (!Q(Quaternion.Concatenate(a, b), 32, 32, 56, -6)) return 2;
        if (!Q(a * 2 - a + Quaternion.Zero, 1, 2, 3, 4)) return 3;
        if (Quaternion.Dot(a, b) != 70 || a.LengthSquared() != 30) return 4;
        if (!Q(Quaternion.Normalize(new Quaternion(0, 3, 0, 4)), 0, .6f, 0, .8f)) return 5;
        if (!float.IsNaN(Quaternion.Normalize(Quaternion.Zero).W)) return 6;
        var conj = Quaternion.Conjugate(new Quaternion(0.0f, -0.0f, 3, -0.0f));
        if (BitConverter.SingleToInt32Bits(conj.X) != int.MinValue ||
            BitConverter.SingleToInt32Bits(conj.Y) != 0 ||
            BitConverter.SingleToInt32Bits(conj.W) != int.MinValue || conj.Z != -3) return 7;
        // The small addend before cancellation is rounded away.
        var c = Compose(new Quaternion(1, 1, 1, 1), new Quaternion(1e20f, -1, -1e20f, 3));
        if (c.X != 1) return 8;
        var identity = Quaternion.Identity;
        if (!Q(Blend(identity, -identity, .5f), 0, 0, 0, 1)) return 9;
        if (!Q(Quotient(a, identity), 1, 2, 3, 4)) return 10;
        // Length squared is exactly 2^-23. The inverse mask must clear all bits.
        var tiny = Quaternion.Inverse(new Quaternion(1f / 4096, 1f / 4096, 0, 0));
        if (!Q(tiny, 0, 0, 0, 0) || BitConverter.SingleToInt32Bits(tiny.X) != 0) return 11;
        if (!Q(Quaternion.Inverse(new Quaternion(1f / 2048, 0, 0, 0)), -2048, 0, 0, 0)) return 12;
        if (!float.IsNaN(Quaternion.Inverse(new Quaternion(float.NaN, 0, 0, 0)).W)) return 13;
        var rotation = Quaternion.Create(new Vector3(0, 0, 1), 0);
        if (Spin(3, 5) != -3 || !V(Vector3.Transform(new Vector3(1, 2, 3), rotation), -1, -2, 3)) return 14;
        // A non-unit rotation scales W along with the other components.
        var scaled = new Quaternion(0, 0, 0, 2);
        if (!Four(Rotate(new Vector4(2, 3, -4, 5), scaled), 8, 12, -16, 20)) return 15;
        if (!Four(Vector4.Transform(new Vector2(2, 3), scaled), 8, 12, 0, 4)) return 16;
        if (!Four(Vector4.Transform(new Vector3(2, 3, 4), scaled), 8, 12, 16, 4)) return 17;
        if (!Q(a, 1, 2, 3, 4) || !Q(b, 5, 6, 7, 8)) return 18;
        return 0;
    }

    static int Matrices() {
        var m = new Matrix4x4(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16);
        var v = new Vector3(1, 2, 3);
        if (!V(Position(v, m), 51, 58, 65)) return 21;
        if (!V(Direction(v, m), 38, 44, 50)) return 22;
        if (!Four(Vector4.Transform(new Vector4(v, 2), m), 64, 72, 80, 88)) return 23;
        if (!Four(Vector4.Transform(new Vector2(1, 2), m), 24, 28, 32, 36)) return 24;
        var normal = Vector2.TransformNormal(new Vector2(1, 2), m);
        if (normal.X != 11 || normal.Y != 14) return 25;
        var copy = m;
        m.Translation = new Vector3(float.NaN, float.PositiveInfinity, float.NaN);
        if (!V(Direction(v, m), 38, 44, 50) || !float.IsNaN(Position(v, m).X)) return 26;
        m.Translation = new Vector3(4, 6, 8);
        if (!V(m.Translation, 4, 6, 8) || m.M44 != 16 || !V(copy.Translation, 13, 14, 15)) return 27;
        var t = Matrix4x4.Transpose(copy);
        if (t.M12 != 5 || t.M43 != 12 || t.M31 != 3 || t.M44 != 16) return 28;
        var r = Matrix4x4.CreateFromQuaternion(new Quaternion(1, 2, 3, 4));
        if (r.M11 != -25 || r.M12 != 28 || r.M13 != -10 ||
            r.M21 != -20 || r.M22 != -19 || r.M23 != 20 ||
            r.M31 != 22 || r.M32 != 4 || r.M33 != -9 || r.M44 != 1) return 29;
        var pose = Pose(new Vector3(2, 3, 4), new Quaternion(0, 0, 1, 0), new Vector3(4, 5, 6));
        if (!V(Position(v, pose), 2, -1, 18)) return 30;
        if (!V(Position(v, Matrix4x4.CreateScale(2, 3, 4, v)), 1, 2, 3)) return 31;
        if (!V(Position(Vector3.Zero, Matrix4x4.CreateScale(3, v)), -2, -4, -6)) return 32;
        if (Shift(1, 4, 6) != 9) return 33;
        var mixed = Matrix4x4.Lerp(Matrix4x4.Identity, Matrix4x4.CreateTranslation(v), .5f);
        if (!V(mixed.Translation, .5f, 1, 1.5f)) return 34;
        var arithmetic = copy * 3 - copy + -copy;
        if (arithmetic.M12 != 2 || arithmetic.M33 != 11 || arithmetic.M44 != 16) return 35;
        var ordered = new Matrix4x4(1e20f,0,0,0, 3,0,0,0, -1e20f,0,0,0, 1,0,0,0);
        if (Position(Vector3.One, ordered).X != 1) return 36;
        var orbit = Orbit(copy, new Quaternion(0, 0, 1, 0));
        if (orbit.M11 != -1 || orbit.M22 != -6 || orbit.M33 != 11 || orbit.M14 != 4 ||
            orbit.M24 != 8 || orbit.M34 != 12 || orbit.M44 != 16 || !V(orbit.Translation, -13, -14, 15)) return 37;
        return 0;
    }

    static int Main() {
        if (FloatBits(-0.0f) != 0x80000000u || ViaCall(-0.0f) != 0x80000000u) return 70;
        if (VectorBits(1.0f, -0.0f, 2.0f) != (0x3f800000u ^ 0x80000000u ^ 0x40000000u)) return 71;
        if (Restore(0x3f800000, 0x40000000, 0x40400000) != 6.0f) return 72;
        if (WordSlot(0xffc12345u) != 0xffc12345u) return 73;
        if (Shifts(0x8000000000000001ul, -1) != 0x7ffffffffffffffeul ||
            Shifts(0x8000000000000001ul, 64) != 0x8000000000000001ul ||
            Shifts32(0x80000001u, 63) != 0x7ffffffeu || Shifts32(21, 32) != 21) return 78;
        if (WordLoop(0xffc12345u, 127) != 0x7fc12345u || WordLoop(0, 0) != 0) return 76;
        if (WordMix(7, 3) != 0xe000000000000000ul || WordMix(0xfff8000000000001ul, 64) != 0xfff8000000000001ul) return 77;
        if (WideBits(-0.0, 1.0) != (0x8000000000000000UL ^ 0x3ff0000000000000UL)) return 74;
        if (BitConverter.IsLittleEndian && NarrowPair(1, 2) != 0x400000003f800000UL) return 75;
        if (ReadSample(5) != 21 || ReadDelta(8) != 5) return 54;
        if (SideEffect(7) != 13 || Nontrivial(5) != 5 || effects != 2 || Dispatch(9) != 9) return 55;
        if (PublishSample(4) != 4 || ((Sample)published!).Weight != 4) return 56;
        if (Private(6) != 10 || Snapshot(7) != -27 || ReadTemporary(8) != 16) return 50;
        if (Publish(3) != 3 || ((Vector3)published!).Z != 4) return 51;
        if (Choose(6, false, published) != 6 || Choose(6, true, published) != 3) return 52;
        try { Retag(1); return 53; } catch (InvalidCastException) {}
        if (DefaultPosition(null, 5) != 5 || DefaultPosition(published, 5) != 3) return 57;
        if (Coalesce(null, 8) != 4 || Coalesce(new Vector3(1, 2, 9), 8) != 9) return 58;
        try { DefaultPosition("wrong", 1); return 59; } catch (InvalidCastException) {}
        try { Coalesce(1, 3); return 60; } catch (InvalidCastException) {}
        if (UseAfterJoin(null, 13) != 13 || ((Vector3)published!).X != 13) return 61;
        var rc = AffineTransforms();
        if (rc != 0) return rc;
        rc = Rotations();
        return rc != 0 ? rc : Matrices();
    }
}
"#;

fn motion() -> Option<PathBuf> {
    static DLL: OnceLock<Option<PathBuf>> = OnceLock::new();
    DLL.get_or_init(|| dotnet::build("cil-motion", MOTION)).clone()
}

#[test]
fn game_transforms_promote_local_fields() {
    let Some(dll) = motion() else { return };
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let def = universe.find_in(asm, "", "Motion").unwrap();
    let mut rt = Runtime::new(universe);
    let ty = rt.ts.type_from_def(def).unwrap();
    for name in [
        "FloatBits", "VectorBits", "Restore", "WordSlot", "WordLoop", "WordMix", "WideBits", "NarrowPair",
        "Spin", "Shift", "Compose", "Position", "Direction", "Rotate", "Orbit", "Quotient", "Blend", "Pose", "Spherical",
        "Private", "ReadTemporary", "Snapshot", "Publish", "Retag", "Choose", "DefaultPosition", "Coalesce", "UseAfterJoin",
        "ReadSample", "ReadDelta", "SideEffect", "Nontrivial", "Dispatch", "PublishSample",
        "AffinePose", "Point2", "Normal2", "AffineProduct", "AffineBlend", "Area", "FromAffine", "Inverse",
    ] {
        let m = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == name).unwrap();
        let p = translate(&mut rt, m).unwrap();
        let has = |op| p.insns().any(|(_, i)| i.opcode() == op);
        let heap = matches!(name, "SideEffect" | "Nontrivial" | "Dispatch" | "PublishSample");
        assert_eq!(has(extops::NEWOBJ), heap, "{name}: {}", p.disassemble());
        assert_eq!(has(Op::Call as u8), heap || matches!(name, "Spherical" | "Snapshot"), "{name}: {}", p.disassemble());
        if matches!(name, "Private" | "ReadTemporary" | "Snapshot" | "Publish" | "Retag" | "Choose") {
            let must_box = matches!(name, "Publish" | "Retag" | "Choose");
            for op in [extops::BOXV, extops::UNBOXV] {
                assert_eq!(has(op), must_box, "{name}: {}", p.disassemble());
            }
        }
        if matches!(name, "DefaultPosition" | "Coalesce" | "UseAfterJoin") {
            assert_eq!(has(extops::BOXV), name == "UseAfterJoin", "{name}: {}", p.disassemble());
            assert!(has(extops::UNBOXV), "{name}: missing checked unbox on object path");
        }
        if matches!(
            name, "Spin" | "Shift" | "Private" | "ReadTemporary" | "ReadDelta"
                | "FloatBits" | "VectorBits" | "Restore" | "WordSlot" | "WordLoop" | "WordMix" | "WideBits"
        ) {
            for op in [extops::FRAME, extops::LEA, extops::LDFLD, extops::STFLD, extops::COPY, extops::ZERO] {
                assert!(!has(op), "{name} still uses {op}: {}", p.disassemble());
            }
        }
    }
}

#[test]
fn game_transforms_and_boxed_values_match_coreclr() {
    let Some(dll) = motion() else { return };
    dotnet::assert_reference(&dll);
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}", run.stderr);
    }
}

#[cfg(feature = "llvm")]
#[test]
fn local_and_struct_abi_transforms_export_without_the_runtime() {
    let Some(dll) = motion() else { return };
    for name in [
        "FloatBits", "VectorBits", "Restore", "WordSlot", "WordLoop", "WordMix", "WideBits", "ViaCall",
        "Private", "ReadTemporary", "ReadSample", "ReadDelta", "Spin", "Shift", "Compose", "Position",
        "Direction", "Rotate", "Orbit", "Pose", "Blend", "Quotient",
        "AffinePose", "Point2", "Normal2", "AffineProduct", "AffineBlend", "Area", "FromAffine", "Inverse",
    ] {
        let mut compiler = match Compiler::for_function(Optimization::None, name, None) {
            Err(e) if e.starts_with("LLVM unavailable") => return,
            other => other.unwrap(),
        };
        let mut rt = Runtime::new(Universe::new());
        rt.compile_llvm(&dll, &mut compiler).unwrap();
        let module = compiler.finish().unwrap_or_else(|e| panic!("{name}: {e}"));
        module.verify().unwrap();
        assert!(module.functions().iter().any(|s| s == name), "{name}");
    }
}

#[cfg(feature = "llvm")]
#[test]
fn bitwise_kernels_preserve_payloads_and_mask_variable_shift_counts() {
    let Some(dll) = motion() else { return };
    for name in ["WordMix", "Shifts", "Shifts32"] {
        let mut compiler = match Compiler::for_function(Optimization::Speed, name, None) {
            Err(e) if e.starts_with("LLVM unavailable") => return,
            other => other.unwrap(),
        };
        Runtime::new(Universe::new()).compile_llvm(&dll, &mut compiler).unwrap();
        let module = compiler.finish().unwrap();
        let jit = module.jit().unwrap();
        let address = jit.address(name).unwrap();
        for n in [-1, 0, 1, 7, 31, 32, 63, 64, 65, 130] {
            let count = n as u32;
            // SAFETY: Each export takes the indicated word width plus a CIL I4
            // and returns a word of the same width. The module outlives each call.
            if name == "Shifts32" {
                let call: extern "C" fn(u32, i32) -> u32 = unsafe { std::mem::transmute(address) };
                let x = 0xffc12345u32;
                assert_eq!(call(x, n), x.wrapping_shl(count) ^ x.wrapping_shr(count) ^ (x as i32).wrapping_shr(count) as u32);
            } else {
                let call: extern "C" fn(u64, i32) -> u64 = unsafe { std::mem::transmute(address) };
                let x = 0xfff8000000000001u64;
                let expected = if name == "WordMix" {
                    x.rotate_right(n.max(0) as u32)
                } else {
                    x.wrapping_shl(count) ^ x.wrapping_shr(count) ^ (x as i64).wrapping_shr(count) as u64
                };
                assert_eq!(call(x, n), expected, "{name}({x:#x}, {n})");
            }
        }
    }
}

#[cfg(feature = "llvm")]
#[test]
fn affine_inverse_native_out_can_alias_the_input() {
    let Some(dll) = motion() else { return };
    let mut compiler = match Compiler::for_function(Optimization::Speed, "Inverse", None) {
        Err(e) if e.starts_with("LLVM unavailable") => return,
        other => other.unwrap(),
    };
    Runtime::new(Universe::new()).compile_llvm(&dll, &mut compiler).unwrap();
    let module = compiler.finish().unwrap();
    module.verify().unwrap();
    let jit = module.jit().unwrap();
    // SAFETY: ref Matrix3x2 is a writable pointer to six consecutive f32
    // values. Managed bool results use the I4 evaluation stack convention.
    let invert: extern "C" fn(*mut f32) -> i32 =
        unsafe { std::mem::transmute(jit.address("Inverse").unwrap()) };
    let mut matrix = [2.0, 0.0, 0.0, 4.0, 6.0, 8.0];
    assert_eq!(invert(matrix.as_mut_ptr()), 1);
    assert_eq!(matrix, [0.5, -0.0, -0.0, 0.25, -3.0, -2.0]);
    assert!(matrix[1].is_sign_negative() && matrix[2].is_sign_negative());
    for x in [0.0, -0.0] {
        matrix = [x, 0.0, 0.0, 1.0, 4.0, 3.0];
        assert_eq!(invert(matrix.as_mut_ptr()), 0);
        assert!(matrix.iter().all(|v| v.to_bits() == 0xffc0_0000));
    }
    for x in [f32::NAN, f32::from_bits(1)] {
        matrix = [x, 0.0, 0.0, 1.0, 4.0, 3.0];
        assert_eq!(invert(matrix.as_mut_ptr()), 1);
        assert!(matrix[0].is_nan() || matrix[0].is_infinite());
    }
}

#[cfg(feature = "llvm")]
#[test]
fn closed_loop_does_not_merge_dead_address_and_comparison_temporaries() {
    let Some(dll) = motion() else { return };
    for level in [Optimization::None, Optimization::Speed, Optimization::Size] {
        let mut compiler = match Compiler::for_function(level, "Tick", None) {
            Err(e) if e.starts_with("LLVM unavailable") => return,
            other => other.unwrap(),
        };
        let mut rt = Runtime::new(Universe::new());
        rt.compile_llvm(&dll, &mut compiler).unwrap();
        let module = compiler.finish().unwrap();
        module.verify().unwrap();
        let jit = module.jit().unwrap();
        // SAFETY: Body is eight dense f32 fields and the remaining inputs
        // are f32 and i32. The borrow ends when Tick returns.
        let tick: extern "C" fn(*mut f32, f32, i32) =
            unsafe { std::mem::transmute(jit.address("Tick").unwrap()) };
        let mut body = [4.0, 0.25, -1.0, 2.0, -4.0, 1.0, 0.0, 0.5];
        let before = body;
        tick(body.as_mut_ptr(), 0.25, 0);
        assert_eq!(body, before);
        tick(body.as_mut_ptr(), 0.25, 3);
        assert_eq!(body, [5.5, 1.0, -0.25, 2.0, 2.0, 1.0, 0.0, 0.5]);
    }
}

#[test]
fn lookalike_rotation_runs_user_code() {
    let Some(dll) = dotnet::build("cil-motion-lookalike", r#"
using System.Numerics;
namespace System.Numerics {
    public struct Quaternion {
        public float X, Y, Z, W;
        public static int Calls;
        public static Quaternion Conjugate(Quaternion q) {
            Calls++;
            q.X += 17;
            return q;
        }
    }
}
class Program {
    static int Main() {
        Quaternion q = default;
        q.X = 3;
        var result = Quaternion.Conjugate(q);
        return Quaternion.Calls == 1 && q.X == 3 && result.X == 20 ? 0 : 1;
    }
}
"#) else { return };
    let run = dotnet::run(&dll, Some("off"), Duration::from_secs(30));
    assert_eq!(run.code, 0, "{}", run.stderr);
}
