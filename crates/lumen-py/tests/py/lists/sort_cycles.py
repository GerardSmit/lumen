rows = [(i % 5, i) for i in range(110)]
calls = []


def key(row):
    calls.append(row[1])
    return row[0]


out = sorted(rows, key=key, reverse=True)
assert calls == list(range(len(rows)))
assert out == [row for k in range(4, -1, -1) for row in rows if row[0] == k]
one = [rows[0]]
one.sort(key=key)
assert calls[-1] == 0 and len(calls) == 111
print(sorted([4, 3, 5, 1, 2]))
print(sorted(["z", "z", "c", "a"], reverse=True))
print(sorted([1.25, 1.0, -2.0]))
