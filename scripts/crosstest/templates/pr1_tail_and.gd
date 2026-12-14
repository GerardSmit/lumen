# crosstest-stress: depths=1,8,50,95,96,97,98,100,119,120,121,128,200,400 iters=20
extends RefCounted

var hits = 0
var total = 0

func finite(v):
	return typeof(v) == TYPE_INT or (typeof(v) == TYPE_FLOAT and is_finite(v))

func both(a, b):
	hits += 1
	return a > 0 and finite(b)

func pick(a):
	return both(a, a) if a > 2 else finite(a)

func either(a):
	return a < 0 or finite(a)

func sum3(a, b, c):
	return a + b + c

func b2i(b):
	return 1 if b else 0

func deep(n):
	if n == 0:
		return str(b2i(finite(2))) + str(b2i(finite(null))) + str(b2i(finite("x"))) + str(b2i(both(1, 2))) + str(b2i(pick(3))) + str(b2i(either(-1)))
	var r = deep(n - 1)
	total = sum3(total, 1, 0)
	return r

func deep_tail(n, acc):
	if n == 0:
		return acc > 0 and finite(acc)
	return deep_tail(n - 1, acc + 1)

func deep_lambda(n):
	var f = func(x): return x > 0 and finite(x)
	if n == 0:
		return f.call(1)
	var r = deep_lambda(n - 1)
	return r and f.call(n)

func deep_mixed(n):
	if n == 0:
		return 1 if pick(5) else 0
	var a = deep_mixed(n - 1)
	var b = 2 if both(n, a) else 3
	return a + b

func main():
	for i in range(__ITERS__):
		var s = deep(__N__)
		var t = b2i(deep_tail(__N__, i))
		var u = b2i(deep_lambda(__N__))
		var m = deep_mixed(__N__)
		var k = sum3(i, 2, 3)
		if i == 0 or i == __ITERS__ - 1:
			print(i, " ", s, " ", t, " ", u, " ", m, " ", k)
	print(hits, " ", total)
