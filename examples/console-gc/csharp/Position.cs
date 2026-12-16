public static class Position {
    public static int lumen_score(int current, int bonus) => unchecked(current + bonus * 3);

    public static double lumen_move(double position, double speed) {
        double next = position + speed;
        if (next >= 256) return next - 256;
        return next;
    }
}
