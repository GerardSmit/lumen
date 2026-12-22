from array import array


def combine(x, y, out, scale, n):
    i = 0
    while i < n:
        out[i] = x[i] + scale * y[i]
        i += 1
    return i


samples = array("d", [0.25, 1.5, 2.0, -3.0, 0.125])
result = array("d", [0.0, 0.0, 0.0, 0.0, 0.0])
print(combine(samples, samples, result, 2.0, 5))
print(result[0], result[1], result[-1])
print(combine(samples, result, result, -0.5, 4))
print(result[0], result[1], result[3], result[4])
print(combine(samples, samples, result, 1.0, 0))

# A checked store must still report an out-of-range value, and a
# failing access must preserve the writes from preceding iterations.
small = array("b", [1, 2, 3])
try:
    small[1] = 128
except OverflowError:
    print("overflow", small[1])
try:
    combine(samples, samples, result, 0.0, 6)
except IndexError:
    print("bounds", result[-1])

# A new allocation changes the address and visible extent of the backing data.
samples.append(-7.5)
print(combine(samples, samples, samples, 1.0, 6), samples[5])
print(array("d", [-0.0])[0])


def shift(x, n):
    return (x << n) ^ (x >> 1)


print(shift(7, 3), shift(-13, 5), shift(1, 65))
try:
    shift(1, -1)
except ValueError:
    print("negative shift")
