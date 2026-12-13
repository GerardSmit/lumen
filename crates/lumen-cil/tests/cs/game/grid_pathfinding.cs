string[] map = { "S..#....", ".#.#.##.", ".#...#..", ".####.#.", "......#E" };
var (w, h) = (map[0].Length, map.Length);
(int, int) start = (0, 0), end = (0, 0);
for (int y = 0; y < h; y++) for (int x = 0; x < w; x++) { if (map[y][x] == 'S') start = (x, y); if (map[y][x] == 'E') end = (x, y); }
var dist = new int[h, w]; for (int y = 0; y < h; y++) for (int x = 0; x < w; x++) dist[y, x] = -1;
var q = new Queue<(int, int)>(); q.Enqueue(start); dist[start.Item2, start.Item1] = 0;
int[] dx = { 1, -1, 0, 0 }, dy = { 0, 0, 1, -1 };
while (q.Count > 0) { var (cx, cy) = q.Dequeue(); for (int k = 0; k < 4; k++) { int nx = cx + dx[k], ny = cy + dy[k]; if (nx < 0 || ny < 0 || nx >= w || ny >= h || map[ny][nx] == '#' || dist[ny, nx] >= 0) continue; dist[ny, nx] = dist[cy, cx] + 1; q.Enqueue((nx, ny)); } }
Console.WriteLine(dist[end.Item2, end.Item1]);
for (int y = 0; y < h; y++) Console.WriteLine(string.Join("", Enumerable.Range(0, w).Select(x => dist[y, x] < 0 ? "#" : (dist[y, x] % 10).ToString())));
