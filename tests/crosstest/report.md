# crosstest report

Command: `crosstest.py fuzz --lang py,luau,gd,cs,js --count 100 --seed 50 --jobs 14 --timeout 20 --max-tests 40`  
Finished: 2026-12-14 15:27:39  
Lumen: lumen 0.1.3, tree 26573d413eca94a4edf182ee5240c4b8beda3c4d (dirty tree), binary `D:\Sources\lumen-targets\crosstest-bin\lumen-cli.exe`

## Totals

| language | reference | programs | reference failures | diverging | per config |
|---|---|---|---|---|---|
| py | Python 3.12.10 | 20 | 0 | 0 | default 0, jit0 0, eager 0, splice 0 |
| luau | Luau CLI (luau.exe) | 20 | 0 | 0 | default 0, jit0 0, eager 0, splice 0 |
| gd | Godot 4.8.stable.official.6b1d9928d | 20 | 0 | 3 | default 3, jit0 3, eager 3, splice 3 |
| cs | .NET SDK 11.0.101 | 20 | 0 | 0 | default 0, jit0 0, eager 0, splice 0 |
| js | node v24.12.0 | 20 | 0 | 0 | default 0, jit0 0, eager 0, splice 0, interp 0, bc0 0, bc0-jit0 0, bc0-eager 0, bc0-splice 0 |

## Signatures (2)

### gd: crash: exit 3221225477 on default, eager, jit0, splice

2 program(s) in this run. Example: gen.py seed 5000077 (crosstest.py gen --lang gd --seed 5000077)  
Archived: `tests/crosstest/corpus/gd/93e69f6d94.gd`  
Repro: `python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/93e69f6d94.gd`

```gdscript
extends RefCounted
func out(x):
	print(x)
func nz(x):
	return 1 if x == 0 else x
func fdivi(a, b):
	var q = a / b
	return q
func fmodi(a, b):
	var r = a % b
	if r != 0 and ((r < 0) != (b < 0)):
		r += b
	return r
func lsum(a):
	var h = 7
	for x in a:
		h = (((h * 31 + x) % 1000003) + 1000003) % 1000003
	return h
var g1 = 0
class K:
	var x
	var y
	func _init(x0, y0):
		x = x0
		y = y0
	func m(a):
		return 10
func f2(p3, p4, p5):
	var v6 = g1
	return ((fdivi(p5, 10) if (not (20 == p4)) else (5 - p5)) != (((-4) - p5) - p3))
func f7(p8, p9):
	var v10 = p8
	for i11 in range(2):
		var v12 = (p8 % 3)
		var o13 = K.new(12, (((((-4) % 1000003) + 1000003) % 1000003) / 7))
		if f2((((fmodi(65535, (-3)) % 1000003) + 1000003) % 1000003), o13.x, ((((v10 + p8) % 1000003) + 1000003) % 1000003)):
			continue
		for i14 in range(1):
			for i15 in range(50):
				var v16 = ((6 + i14) * i15)
				var o17 = K.new(o13.x, (1 if ((i14 != 11) and (p9 <= 11)) else 0))
	var v18 = (((((((-740) - (-1)) - v10) - p8) % 1000003) + 1000003) % 1000003)
	if (f2(523, 271, (1 if (99991 <= v18) else 0)) or (fdivi(p8, 10) > (1 if (v18 != p9) else 0))):
		var v19 = (((((p8 * (v18 if (p9 > (-18)) else p8)) - (((-9) + v10) - fmodi(65535, (-3)))) % 1000003) + 1000003) % 1000003)
		out((-759))
	return (((v18 <= (-26)) and (p9 <= p8)) or f2((-2), ((((v18 + p9) % 1000003) + 1000003) % 1000003), (-8)))
func f20(p21):
	for i22 in range(200):
		var v23 = ((((p21 + (((-426) - i22) + 19)) % 1000003) + 1000003) % 1000003)
	return p21
func f24(p25):
	var v26 = 3
	var v27 = p25
	if (((299 - v27) - (v26 + v27)) != (v27 if ((v26 >= p25) and (9 > v26)) else (-4))):
		if ((((-486) if (v27 < 18) else p25) + p25) > ((v27 if (v26 == v27) else 1) + 35)):
			return (1 if (((v27 != p25) and (12 == v26)) or true) else 0)
		for i28 in range(7):
			var v29 = g1
			var v30 = g1
			v29 = ((((v29 + v27) % 1000003) + 1000003) % 1000003)
			if ((-132) <= i28):
				break
		v27 = ((((v27 + ((((((((10 % 1000003) + 1000003) % 1000003) + (v26 * p25)) / (-3)) % 1000003) + 1000003) % 1000003)) % 1000003) + 1000003) % 1000003)
	else:
		if ((p25 / nz((126 + (-6)))) >= v27):
			return ((((65535 + ((v26 if (5 <= (-15)) else p25) * p25)) % 1000003) + 1000003) % 1000003)
		if (((v26 + 7) > v26) or (not (v26 > v26))):
			var v31 = (((((v26 * (1 if (v26 < 9) else 0)) + ((16 / nz((-5))) + v27)) % 1000003) + 1000003) % 1000003)
		for i32 in range(3):
			var a33 = [v27, (((((p25 + i32) * (p25 if (p25 >= p25) else v26)) % 1000003) + 1000003) % 1000003)]
			v26 = (i32 - i32)
			for i34 in range(20):
				var v35 = v27
				if ((20 + a33[fmodi(p25, a33.size())]) > v35):
					return (938 + i32)
				if ((v35 == (v26 / (-3))) and ((((-6) == v27) or (i34 < (-1000))) and ((i32 <= (-7)) and (v35 <= (-6))))):
					continue
				var a36 = [((2 * 18) % 13), (((((1 if (v35 > v27) else 0) - (p25 * i34)) % 1000003) + 1000003) % 1000003)]
			var v37 = g1
	v27 = ((((v27 + v27) % 1000003) + 1000003) % 1000003)
	return v26
func f38(p39, p40, p41):
	if (1048576 == f24(p39)):
		return 159
	var v42 = g1
	var v43 = p41
	return [v42].map(f24)[0]
func f44(p45, p46, p47):
	for i48 in range(1):
		var a49 = [(1 if f2(p45, i48, p46) else 0), ((((p46 * ((((p46 * i48) % 1000003) + 1000003) % 1000003)) % 1000003) + 1000003) % 1000003), ((((i48 - [p46].map(f20)[0]) % 1000003) + 1000003) % 1000003), p45]
	for i58 in range(2):
		var a59 = [(((((7 + p47) * p47) % 1000003) + 1000003) % 1000003), fmodi(f38(9, i58, p46), 5)]
		for i60 in range(50):
			if ((-6) != ((p45 if (i58 > 5) else p47) % (-3))):
				break
	out(f38(((p45 if (p46 > p45) else p45) * (1 if (p45 > p46) else 0)), (((((p46 / 1) - f38(8, p47, p45)) % 1000003) + 1000003) % 1000003), fdivi(fmodi(p46, nz(p45)), nz(p47))))
	return (f2(11, ((((p47 * p46) % 1000003) + 1000003) % 1000003), fmodi((-9), (-1))) and f2((1 if (p46 >= p46) else 0), 12, 13))
func f66(p67):
	for i68 in range(1):
		if (i68 <= i68):
			var v69 = ((((((i68 - i68) if (6 != (-202)) else i68) - ([i68].map(f24)[0] - i68)) % 1000003) + 1000003) % 1000003)
		else:
			var b70 = (((i68 * i68) + fmodi(p67, (-2))) != i68)
			var v71 = g1
			for i72 in range(200):
				var v73 = (((((i68 - (1 if b70 else 0)) + v71) % 1000003) + 1000003) % 1000003)
				var v74 = v71
	if ((((-1048576) == p67) or (p67 > 11)) or ((p67 if (p67 == (-7)) else p67) == (((p67 % 1000003) + 1000003) % 1000003))):
		var v75 = p67
	var v76 = g1
	return (15 > ((p67 + 14) + v76))
func f77(p78):
	var v79 = f24((((((p78 + 2) - p78) % 1000003) + 1000003) % 1000003))
	v79 = f38(p78, (-1), 1048576)
	v79 = ((((v79 + p78) % 1000003) + 1000003) % 1000003)
	return ((f38(v79, p78, v79) < (-1)) or (fmodi((-4), (-1)) == p78))
func f81(p82):
	return func(x83): return (((((x83 + 1) + f38((-3), x83, p82)) % 1000003) + 1000003) % 1000003)
func f84(p85, p86):
	if (p85 <= 0):
		var v87 = g1
		return fmodi(p86, 13)
	var o88 = K.new((-9), f38(((-8) * p85), fdivi((-3), 10), ((((p85 + p86) % 1000003) + 1000003) % 1000003)))
	return f84((p85 - 1), ((((p86 + 1) % 1000003) + 1000003) % 1000003))
func f89(p90, p91):
	if (p90 <= 0):
		return (f66((15 + p90)) and f2((1 if (p91 != p90) else 0), f38(5, (-472), 8), (20 - p90)))
	return ((true or (p90 > 0)) and f89((p90 - 1), p90))
func main():
	var c92 = f81(38)
	out(c92.call(0))
	out(c92.call(9))
	out(f38(16, 51, 44))
	var v94 = 2
	out(f84(95, 26))
	var v98 = 9
	for i97 in range(10):
		v98 = (((((v98 * 7) + f84(95, (i97 - 1))) % 1000003) + 1000003) % 1000003)
	out(v98)
	out(f20((-30)))
	var v100 = 0
```

Expected (reference):
```
4
13
3
4
353325
-30
```
Actual (default, crash):
```
4
13
3
```

### gd: crash: >> SCRIPT ERROR at PROG:# on FN(): Attempt to call a non-callable value. on default, eager, jit0, splice

1 program(s) in this run. Example: gen.py seed 5000032 (crosstest.py gen --lang gd --seed 5000032)  
Archived: `tests/crosstest/corpus/gd/7bf4735e64.gd`  
Repro: `python3 -B scripts/crosstest/crosstest.py repro tests/crosstest/corpus/gd/7bf4735e64.gd`

```gdscript
extends RefCounted
func out(x):
	print(x)
var cks = 7
func chk(x):
	cks = (((cks * 31 + x) % 1000003) + 1000003) % 1000003
func nz(x):
	return 1 if x == 0 else x
func fdivi(a, b):
	var q = a / b
	if a % b != 0 and ((a < 0) != (b < 0)):
		q -= 1
	return q
func fmodi(a, b):
	var r = a % b
	if r != 0 and ((r < 0) != (b < 0)):
		r += b
	return r
func lsum(a):
	var h = 7
	for x in a:
		h = (((h * 31 + x) % 1000003) + 1000003) % 1000003
	return h
var g1 = 3
class K:
	var x
	var y
	func _init(x0, y0):
		x = x0
		y = y0
	func m(a):
		return (1 if (((-7) <= a) and (a == a)) else 0)
func f2(p3, p4, p5):
	var v6 = ((((p4 * p4) % 1000003) + 1000003) % 1000003)
	var o7 = K.new((((-9) % (-7)) + (12 + 9)), ((((p3 + p3) % 1000003) + 1000003) % 1000003))
	return (((fdivi(((v6 + (-1)) - ((-433) - p4)), 2) % 1000003) + 1000003) % 1000003)
func f8(p9, p10, p11):
	for i12 in range(2):
		for i13 in range(2):
			for i14 in range(5):
				var v15 = ((((f2(15, (12 + i14), p11) + ((((p10 if (i13 >= (-1)) else p11) % 1000003) + 1000003) % 1000003)) % 1000003) + 1000003) % 1000003)
				var v16 = g1
				if ((((p10 > 10) and (p11 <= v16)) and (p10 != p10)) and (((-2) - v15) > f2(p11, v16, p10))):
					break
			var a17 = [(1 if ((14 != (-264)) and (p9 < p10)) else 0)]
			if (f2(fdivi(p9, nz(i13)), a17[fmodi(714, a17.size())], p10) != ((337 if (596 != 2) else 20) + (1 if (p9 > i12) else 0))):
				var v18 = 203
			chk(lsum(a17))
		chk(p10)
		g1 = i12
	if (not (((p9 <= p10) or (877 == p9)) or (p11 != (-5)))):
		f2((((f2(17, p10, p10) % 1000003) + 1000003) % 1000003), fmodi(861, (-1)), fmodi(f2(p9, 7, (-8)), 13))
	g1 = (((((1 - p9) * p11) % 1000003) + 1000003) % 1000003)
	chk(g1)
	return (((8 > p10) and ((p11 >= p11) and (p10 < p9))) or (not ((-1048576) < p9)))
func f19(p20):
	for i21 in range(1):
		var v22 = (1 if (((-8) + i21) != f2(99991, 575, i21)) else 0)
		for i23 in range(20):
			if (i23 >= f2(p20, v22, 598)):
				var v24 = ((((((p20 - p20) - 16) + i21) % 1000003) + 1000003) % 1000003)
			else:
				var v25 = ((((v22 + 19) % 1000003) + 1000003) % 1000003)
			var o26 = K.new((((((-336) + p20) % 1000003) + 1000003) % 1000003), p20)
			v22 = o26.m(f2(((((-642) % 1000003) + 1000003) % 1000003), 6, (1 if (654 >= (-720)) else 0)))
		var s27 = (("zgy" + str(f2((-9), i21, 16))) + str(f2((((((-7) + p20) % 1000003) + 1000003) % 1000003), 9, fmodi(99991, 1))))
		var v28 = (1 if (18 >= (v22 * (-31))) else 0)
	return (f2(((((p20 * p20) % 1000003) + 1000003) % 1000003), p20, f2((-4), p20, p20)) if ((20 != p20) and (p20 != 865)) else f2(p20, ((((p20 + 19) % 1000003) + 1000003) % 1000003), f2(730, p20, 17)))
func f29(p30):
	for i31 in range(1):
		if f8((-8), f2(((((p30 * p30) % 1000003) + 1000003) % 1000003), (((4 % 1000003) + 1000003) % 1000003), p30), ((1 if false else 0) / 13)):
			var i32 = 0
			while i32 < 100:
				i32 += 1
				var v33 = i32
				chk(v33)
			chk((-625))
			f2((((p30 % 1000003) + 1000003) % 1000003), f2(f2(i31, i31, 13), (((p30 % 1000003) + 1000003) % 1000003), p30), i31)
	return ((1 if ((17 <= p30) and (8 < p30)) else 0) - (p30 % 2))
func f34(p35):
	var v36 = g1
	var i37 = 0
	while i37 < 1:
		i37 += 1
		v36 = f19(p35)
		if (16 >= p35):
			continue
		if (((p35 if (v36 > 13) else v36) != fdivi(p35, 3)) or ((-6) <= f2(v36, (-6), v36))):
			continue
	return (p35 > (10 - v36))
func f39(p40):
	return func(x41): return (1 if (p40 < 99991) else 0)
func f42(p43):
	var v45 = [p43]
	var lx44 = func(x44):
		v45[0] = (((((v45[0] * 1) + x44) % 1000003) + 1000003) % 1000003)
		return v45[0]
	return lx44
func f46(p47, p48):
	if (p47 <= 0):
		for i49 in range(1):
			var v50 = p47
			chk(v50)
			f29((-629))
			var v51 = ((((v50 + 17) % 1000003) + 1000003) % 1000003)
		f2(((p47 - (-7)) if (p47 < 1000002) else (982 + (-3))), p48, (1 if (p48 == p47) else 0))
		return ((((f2((((((-8) - p48) % 1000003) + 1000003) % 1000003), p48, p47) if ((1 if (183 != p48) else 0) >= (p48 / 3)) else (((((-9) % 1000003) + 1000003) % 1000003) * f2(p47, 15, p47))) % 1000003) + 1000003) % 1000003)
	return (f46((p47 - 1), p48) if (((-8) < 12) and ((-362) < (-9))) else (((((p47 - p48) / nz([p48].map(f19)[0])) % 1000003) + 1000003) % 1000003))
func f52(p53, p54):
	if (p53 <= 0):
		return (-5)
	g1 = p54
	var s55 = "yzbyg"
	return f52((p53 - 1), 93)
func f56(p57, p58):
	if (p57 <= 0):
		return (f34((p57 % nz(p57))) and f34((p57 + p57)))
	return (((117 < 65535) or (p58 == p58)) or f56((p57 - 1), (((fmodi(13, nz(p57)) % 1000003) + 1000003) % 1000003)))
func f59(p60):
	if (p60 <= 0):
		var v61 = g1
		chk(v61)
		return (1 if ((v61 + 14) == p60) else 0)
	var v62 = [(p60 - 1)].map(f59)[0]
	return (v62 + 0)
func f63(p64):
	var v65 = p64
	chk(v65)
	var v66 = g1
	var c67 = f42(7)
	return f59(120)
func main():
	out(cks)
	var v72 = (((((12 - 9) - [(-8)].map(f63)[0]) % 1000003) + 1000003) % 1000003)
	out((1 if f56(100, 52) else 0))
	var v74 = 9
	out(cks)
	var v78 = f2(((v72 * 3) % (-3)), ((((((-8) + v72) if (v72 < 11) else v72) % 1000003) + 1000003) % 1000003), (1 if false else 0))
	chk(f2(f63((16 % nz(v72))), v72, ((((v78 - (1 if (v72 < v72) else 0)) % 1000003) + 1000003) % 1000003)))
```

Expected (reference):
```
7
1
6482
```
Actual (default, crash):
```
7
1
6482
>> SCRIPT ERROR at PROG:# on FN(): Attempt to call a non-callable value.
```

