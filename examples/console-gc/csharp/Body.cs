public sealed class Body {
    public double x;
    public double speed;
}
public static class Movement {
    public static double lumen_integrate(Body body) {
        body.x = body.x + body.speed;
        return body.x;
    }
    public static double lumen_collide(Body a, Body b, double dt) {
        double speed = a.speed;
        a.speed = b.speed;
        b.speed = speed;
        a.x = a.x + a.speed * dt;
        b.x = b.x + b.speed * dt;
        return a.x + b.x;
    }
}
