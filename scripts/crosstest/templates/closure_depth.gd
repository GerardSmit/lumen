# crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200,300 iters=5
extends RefCounted

var made = []

func mk(n):
	var c = [n]
	var inc = func():
		c[0] = (c[0] * 3 + 1) % 1009
		return c[0]
	var get = func(): return c[0] > 0 and c[0] < 2000
	made.append(inc)
	if n == 0:
		return [inc, get]
	var r = mk(n - 1)
	c[0] += r[0].call()
	return [func(): return r[0].call() + inc.call(), func(): return r[1].call() and get.call()]

func counter_at(n):
	if n == 0:
		var k = [0]
		return func():
			k[0] += 1
			return k[0]
	var f = counter_at(n - 1)
	f.call()
	return f

func main():
	for i in range(__ITERS__):
		made.clear()
		var fo = mk(__N__)
		var s = 0
		for j in range(20):
			s = (s + fo[0].call()) % 1000003
		var t = 0
		for m in made:
			t = (t * 7 + m.call()) % 1000003
		var c = counter_at(__N__)
		if i == 0 or i == __ITERS__ - 1:
			print(s, " ", t, " ", fo[1].call(), " ", c.call(), " ", c.call())
