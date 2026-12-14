# crosstest-stress: depths=1,8,50,95,96,97,98,100,120,128,200,400 iters=5
extends RefCounted

var g = 1

func hot(x):
	return true if x > 0 and (x & 1) == 0 else (x > 10 and hot2(x - 1))

func hot2(x):
	return x % 3 == 0 or x % 5 == 0

func hot_int(x, y):
	return hot_int2(x + y) if y > 0 else x - 1

func hot_int2(x):
	return x % 97

func is_even(n):
	return n == 0 or is_odd(n - 1)

func is_odd(n):
	return n != 0 and is_even(n - 1)

func cold(n, acc):
	if n == 0:
		var s = 0
		for i in range(50):
			s += (1 if hot(i) else 0) + hot_int(i, i & 3)
		return s + acc
	var r = cold(n - 1, acc + (1 if hot(n) else 0))
	g = (g * 31 + r) % 1000003
	return r

func cold_ternary(n):
	if n <= 0:
		return hot_int(n, 1)
	return cold_ternary(n - 1) if n % 2 else hot_int(cold_ternary(n - 2), 1)

func main():
	for i in range(2000):
		hot(i)
		hot_int(i, i & 1)
	for i in range(__ITERS__):
		var r = [cold(__N__, 0), is_even(__N__), is_odd(__N__), is_even(__N__ + 1), cold_ternary(__N__), g]
		if i == 0 or i == __ITERS__ - 1:
			print(r)
