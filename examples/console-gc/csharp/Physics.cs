using System.Numerics;
using System.Runtime.CompilerServices;

// Exactly eight single-precision fields in storage order. The console owns
// the component and the strong reference to its actor.
public struct BodyState
{
    public Vector3 Position;
    public Vector3 Velocity;
    public float Floor;
    public float Restitution;
}

public static class Physics
{
    // Keep an actual private aggregate call in the emitted module. The
    // public wrapper has a stable C ABI even when the CPU lacks SIMD.
    [MethodImpl(MethodImplOptions.NoInlining)]
    private static Vector3 Integrate(Vector3 p, Vector3 velocity, float dt)
        => p + velocity * dt;

    public static Vector3 lumen_predict(Vector3 p, Vector3 velocity, float dt)
        => Integrate(p, velocity, dt);

    public static void lumen_tick(ref BodyState body, float dt, int steps)
    {
        for (int step = 0; step < steps; ++step)
        {
            body.Position = Integrate(body.Position, body.Velocity, dt);
            if (body.Position.Y < body.Floor && body.Velocity.Y < 0)
            {
                body.Position.Y = body.Floor;
                body.Velocity.Y = -body.Velocity.Y * body.Restitution;
            }
        }
    }
}
