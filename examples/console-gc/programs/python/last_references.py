# The host checks after every program that nothing was left behind.
class Base:
    pass


def plain(classes):
    count = 0
    for c in classes:
        if c is object:
            count += 1
    return count


def first(rows, wanted):
    for row in rows:
        kept = row
        if kept is wanted:
            return "found"
    return "missing"


rows = [[1], [2], [3]]
for _ in range(3):
    print(plain([Base, object, int, object]), plain([]), first(rows, rows[2]), first(rows, None))
