const lines = [];
const say = (...a) => lines.push(a.map(String).join(' '));
class A { static x = 1; static y = 2; static f() { return 'f' + this.x; } static get g() { return 'g' + this.y; } }
class B extends A { static z = 9; }
class C extends B {}
function F() {} F.x = 1; F.m = () => 'm1';
const rx = c => c.x, ry = c => c.y, rz = c => c.z, rf = c => c.f(), rg = c => c.g, wx = (c, v) => { c.x = v; }, wy = (c, v) => { c.y = v; };
const many = (f, ...a) => { let r; for (let i = 0; i < 300; i++) r = f(...a); return r; };
const all = tag => say(tag, ...[A, B, C].flatMap(c => [many(rx, c), many(ry, c), many(rz, c), many(rf, c), many(rg, c)]), many(rx, F));
all('start');
many(wx, A, 5); all('A.x=5');
many(wx, C, 6); all('C.x=6');
many(wx, B, 'text' + many.length); all('B.x=text');
delete C.x; all('delete C.x'); delete B.x; all('delete B.x');
for (let i = 0; i < 50; i++) A['k' + i] = i; all('fifty more');
many(wx, A, [1, 2]); all('A.x=list');
Object.defineProperty(A, 'x', { value: 'locked', writable: false, configurable: true }); all('locked');
try { many(wx, A, 8); say('no error'); } catch (e) { say(e.constructor.name); } all('after store');
Object.defineProperty(A, 'x', { value: 'again', configurable: true }); all('redefined');
Object.defineProperty(A, 'x', { get() { return 'got' + this.y; }, set(v) { this.w = v; }, configurable: true }); all('getter');
many(wx, C, 77); say(C.w, Object.keys(C).join(), A.w); all('after setter');
Object.defineProperty(A, 'x', { value: 3, writable: true, enumerable: true, configurable: true }); all('plain again');
many(wx, A, 4); all('A.x=4');
Object.defineProperty(A, 'g', { get() { return 'other' + this.x; } , configurable: true }); all('other getter');
class D { static x = 'D'; static y = 'Dy'; static f() { return 'Df'; } static get g() { return 'Dg'; } }
Object.setPrototypeOf(B, D); all('B under D');
Object.setPrototypeOf(B, A); all('B under A');
Object.setPrototypeOf(B, F); say(many(rx, C), many(ry, C), many(rz, C), typeof C.f, typeof C.m, C.m()); F.x = 'Fx'; F.m = () => 'm2'; say(many(rx, C), C.m()); delete F.x; say(many(rx, C)); F.x = 2;
Object.setPrototypeOf(B, A); all('B under A again');
Object.freeze(A); try { many(wx, A, 100); say('no error'); } catch (e) { say(e.constructor.name); } all('frozen');
try { many(wx, B, 100); say('no error'); } catch (e) { say(e.constructor.name); } all('B with frozen parent');
Object.preventExtensions(C); try { many(wx, C, 1); say('no error'); } catch (e) { say(e.constructor.name); }
many(wx, F, 12); say(many(rx, F)); Object.freeze(F); try { many(wx, F, 13); } catch (e) { say(e.constructor.name); } say(many(rx, F));
// Values with an owner of their own that go while they are replaced.
class H { static held = null; } let gone = 0;
const hold = v => { H.held = v; return H.held; };
for (let i = 0; i < 1000; i++) { hold({ i, next: H.held && i % 7 ? H.held : null }); let c = H.held, n = 0; while (c) { n++; c = c.next; } gone += n; }
say(gone, H.held.i); H.held = H; say(H.held === H, hold(H).held === H, H.held.held.name); H.held = 'a' + gone; say(H.held); hold(undefined); say(H.held, 'held' in H);
// A key that is no constant, and one that comes later.
const key = 'he' + 'ld'; H[key] = 5; say(many(c => c.held, H)); delete H[key]; say(many(c => c.held, H)); H[key] = 6; say(many(c => c.held, H)); H[key]++; say(H.held, many(c => c.held, H));
// A table that forgets compiled places while a loop runs.
class L { static n = 0; static m = 0; } let sum = 0;
for (let i = 0; i < 400; i++) { L.n += i; sum += L.n; if (i % 50 === 0) L['a' + i] = i; if (i % 90 === 0) { delete L['a' + (i - 40)]; delete L.m; } if (i % 90 === 1) L.m = i; sum += L.m ?? 1; }
say(sum, L.n, L.m, Object.keys(L).join());
say(typeof A.missing, many(c => c.missing, C)); Function.prototype.missing = 'found'; say(many(c => c.missing, C), many(c => c.missing, D), many(c => c.missing, F)); D.missing = 1; say(many(c => c.missing, D)); delete Function.prototype.missing; say(many(c => c.missing, C), many(c => c.missing, D));
say(many(c => c.name, C), many(c => c.length, C), many(c => c.prototype === C.prototype, C)); 
console.log(lines.join('\n'));
