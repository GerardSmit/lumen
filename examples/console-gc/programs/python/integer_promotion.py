def cross(x):
    high = x + 1
    square = high * high
    print(high, square // high, square % (high + 1))
    print(high - x, x - high, high / high)
    mapping = {high: 11, square: 17}
    print(mapping[x + 1], mapping[high ** 2])


cross(9223372036854775807)
cross(18446744073709551614)
cross(18446744073709551615)
print(18446744073709551615 > 9223372036854775808)
print(18446744073709551615 < 18446744073709551616)
print((18446744073709551615 ^ 9223372036854775808) - 9223372036854775807)
