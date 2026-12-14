# crosstest: crash: exit 3221225477 on default, eager, jit0, splice (6 program(s) seen)
# origin: gen.py seed 3002760 (crosstest.py gen --lang gd --seed 3002760)
# config default: (no LUMEN_* variables)
# reference: Godot 4.8.stable.official.6b1d9928d
# lumen: lumen 0.1.3, tree f5345987a18c32a2122d2d0512254a842b355c12 (dirty tree), binary built 2026-12-14T13:38:30
# repro: python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/93e69f6d94.gd
# expected (reference):
# | 6
# actual (default, crash):
# | 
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
class K:
	var x
	func _init(x0, y0):
		x = x0
func f3(p4, p5):
	return (6 - (1 if (not ((-8) < p4)) else 0))
func f15(p16):
	return 14
func f48(p49, p50):
	if (p49 <= 0):
		return ((-9) % 10)
	var v53 = f48((p49 - 1), (((((p50 * p50) - p49) % 1000003) + 1000003) % 1000003))
	return ((((v53 + (fdivi(10, nz(p49)) + p49)) % 1000003) + 1000003) % 1000003)
func f58(p59):
	var v60 = (((((fmodi((-4), 3) + (p59 + 1000002)) * (((f48(97, p59) % 1000003) + 1000003) % 1000003)) % 1000003) + 1000003) % 1000003)
	var i61 = 0
	while i61 < 3:
		i61 += 1
		var o62 = K.new((p59 % 7), ((9 - 13) if ((-9) >= p59) else [i61].map(f15)[0]))
	return f3(v60, (-639))
func main():
	out(f58(8))
