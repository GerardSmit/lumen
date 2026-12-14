# crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200 iters=10
extends RefCounted

var calls = 0
var inner = {}

func key(x):
	calls += 1
	return (x * 7) % 11

func via_sort(n):
	if n == 0:
		return 1
	inner[n] = 0
	var a = [3, 1, 2]
	a.sort_custom(func(x, y):
		if inner[n] == 0:
			inner[n] = via_sort(n - 1) + 1
		var kx = key(x)
		var ky = key(y)
		return kx < ky or (kx == ky and x < y))
	return inner[n] + a[0]

func via_map(n):
	if n == 0:
		return 0
	return [n - 1].map(via_map)[0] + 1

func via_reduce(n):
	if n == 0:
		return 0
	return [1, 2].reduce(func(acc, v): return acc + (via_reduce(n - 1) if v == 1 else 1), 0)

func tail_and(x):
	return x > 0 and key(x) >= 0

func via_filter(n):
	if n == 0:
		return [1, 2, 3].filter(tail_and).size()
	return [n].filter(func(v): return true).map(func(v): return via_filter(v - 1))[0] + 1

func via_any(n):
	if n == 0:
		return 0
	var r = [0]
	[n].any(func(v):
		r[0] = via_any(v - 1) + 1
		return true)
	return r[0]

func main():
	for i in range(__ITERS__):
		var r = [via_sort(__N__), via_map(__N__), via_reduce(__N__), via_filter(__N__), via_any(__N__)]
		if i == 0 or i == __ITERS__ - 1:
			print(r)
	print(calls > 0)
