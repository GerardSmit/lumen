# crosstest: crash: >> SCRIPT ERROR at PROG:# on FN(): Invalid call to function '<anonymous lambda>' in base 'GDScript'. Expected # argument(s). on default, eager, jit0, splice (2 program(s) seen)
# origin: gen.py seed 3001195 (crosstest.py gen --lang gd --seed 3001195)
# config default: (no LUMEN_* variables)
# reference: Godot 4.8.stable.official.6b1d9928d
# lumen: lumen 0.1.3, tree f5345987a18c32a2122d2d0512254a842b355c12 (dirty tree), binary built 2026-12-14T13:38:30
# repro: python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/affb776105.gd
# expected (reference):
# | 0
# | 1000000
# | 999997
# | 999994
# | 999991
# actual (default, crash):
# | 0
# | 1000000
# stderr (default): >> SCRIPT ERROR at PROG:# on FN(): Invalid call to function '<anonymous lambda>' in base 'GDScript'. Expected # argument(s).
# stderr (default): >> SCRIPT ERROR at PROG:# on f#(): Invalid call to function '<anonymous lambda>' in base 'GDScript'. Expected # argument(s).
func out(x):
	print(x)
func nz(x):
	return 1 if x == 0 else x
func fdivi(a, b):
	var q = a / b
	return q
func fmodi(a, b):
	var r = a % b
	return r
var g1 = 8
var g2 = 1
class K:
	var x
	var y
	func _init(x0, y0):
		x = x0
func f4(p5):
	return (1 if (p5 == 653) else 0)
func f18(p19, p20, p21):
	for i22 in range(1):
		var o23 = K.new(p21, f4((1 if (i22 > (-7)) else 0)))
	var v30 = g2
	return (((p20 - p20) - 1048576) >= (p21 - (p21 + v30)))
func f31(p32):
	var a33 = [p32]
	return (f18((p32 if (3 == 10) else 14), p32, 311) and f18(p32, ((((p32 + p32) % 1000003) + 1000003) % 1000003), (p32 / nz(p32))))
func f34(p35):
	if (f31(fmodi(8, 1)) and false):
		var o36 = K.new(f4(1000002), f4(p35))
	var o40 = K.new(f4(((((5 - p35) % 1000003) + 1000003) % 1000003)), ((((p35 * 639) % 1000003) + 1000003) % 1000003))
	var o41 = K.new(o40.y, o40.x)
	return (not false)
func f42(p43):
	return func(x44): return x44
func f45(p46):
	var v48 = [p46]
	var lx47 = func(x47):
		return v48[0]
	return lx47
func f49(p50, p51):
	var v58 = 5
	return (f49((p50 - 1), p51) if ((p51 if (v58 < 4) else p51) <= (v58 - v58)) else (-547))
func f59(p60, p61):
	if (p60 <= 0):
		return p60
	return f59((p60 - 1), (((((1 if (p60 == p60) else 0) + (p61 + p60)) % 1000003) + 1000003) % 1000003))
func f68(p69):
	var a70 = [((((4 % (-1)) % 1000003) + 1000003) % 1000003), ((((fmodi((-1), nz(676)) + f4(p69)) % 1000003) + 1000003) % 1000003), p69, ((((fdivi(4, 2) - (p69 - p69)) % 1000003) + 1000003) % 1000003)]
	for i71 in range(64):
		if f34(f59(50, i71)):
			return p69
	return f59(300, f49(300, p69))
func main():
	if (141 != [((-913) if ((-9) < 65535) else 5)].map(f68)[0]):
		g1 = 627
	var c78 = f42(26)
	var c79 = f45(38)
	for i82 in range(5):
		out((((([(-991)].map(f4)[0] - ((i82 + i82) + i82)) % 1000003) + 1000003) % 1000003))
		var a83 = [i82, ((((i82 - i82) % 1000003) + 1000003) % 1000003), (i82 + ((-507) % (-7)))]
		var a84 = a83.map(f68)
