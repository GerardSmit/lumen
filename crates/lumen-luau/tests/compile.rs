//! The Luau compiler: every conformance script compiles to verified bytecode, and compiled
//! snippets run on a small stub language (numbers, byte strings, simple tables, closures,
//! print to a buffer) built here.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_luau::compile::{compile_source, CompileTarget, FuncInfo};
use lumen_luau::extops;
use lumen_vm::bytecode::*;
use lumen_vm::exec::IcSlot;
use lumen_vm::value::VmValue;

#[test]
fn typed_native_hints_round_trip_in_an_ordinary_bytecode_image() {
    use lumen_luau::{debugger::proto_of, Runtime, Value};
    let image = Runtime::new()
        .compile_image(
            b"--!native\nlocal function move(x: number, dx: number) return x + dx end\nreturn move(40, 2)",
            "=move",
        )
        .unwrap();
    let mut runtime = Runtime::new();
    let (main, name) = runtime.load_image(&image).unwrap();
    assert_eq!(name, "=move");
    let root = proto_of(&main).unwrap();
    assert!(root.data.native);
    assert!(root.native_requested());
    assert_eq!(&*root.protos[0].data.param_masks, &[1 << 2, 1 << 2]);
    assert_eq!(root.protos[0].param_guards(), root.protos[0].data.param_masks);
    let result = runtime.run_main(main, &[]).unwrap();
    assert!(matches!(result.as_slice(), [Value::Num(42.0)]));
}

type NativeFn = fn(&mut Stub, &mut Thread<Stub>, NativeCall) -> Result<NativeRet, V>;

#[repr(u8)]
#[derive(Clone, Default)]
enum V {
    #[default]
    Nil = 0,
    Bool(bool) = 1,
    Num(f64) = 2,
    Str(Rc<Vec<u8>>) = 3,
    Table(Rc<RefCell<Tab>>) = 4,
    Func(Rc<Closure<Stub>>) = 5,
    Native(NativeFn) = 6,
    Cell(Rc<RefCell<V>>) = 7,
}

impl std::fmt::Debug for V {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

// SAFETY: `repr(u8)` with fixed discriminants, payloads at offset 8, one-pointer handles, `Nil`
// is tag 0.
unsafe impl VmValue for V {
    const BOOL_TAG: u8 = 1;
}
lumen_vm::assert_value_layout!(V, num: V::Num(-1.5), bool: V::Bool(true));

impl V {
    fn s(b: &[u8]) -> V {
        V::Str(Rc::new(b.to_vec()))
    }
    fn table() -> V {
        V::Table(Rc::new(RefCell::new(Tab::default())))
    }
    fn raw_eq(&self, o: &V) -> bool {
        match (self, o) {
            (V::Nil, V::Nil) => true,
            (V::Bool(a), V::Bool(b)) => a == b,
            (V::Num(a), V::Num(b)) => a == b,
            (V::Str(a), V::Str(b)) => a == b,
            (V::Table(a), V::Table(b)) => Rc::ptr_eq(a, b),
            (V::Func(a), V::Func(b)) => Rc::ptr_eq(a, b),
            (V::Native(a), V::Native(b)) => *a as usize == *b as usize,
            (V::Cell(a), V::Cell(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
    fn text(&self) -> String {
        match self {
            V::Nil => "nil".into(),
            V::Bool(b) => b.to_string(),
            V::Num(n) => fmt_num(*n),
            V::Str(s) => String::from_utf8_lossy(s).into_owned(),
            V::Table(_) => "table".into(),
            V::Func(_) | V::Native(_) => "function".into(),
            V::Cell(_) => "cell".into(),
        }
    }
}

fn fmt_num(n: f64) -> String {
    if n.is_nan() {
        "nan".into()
    } else if n.is_infinite() {
        if n > 0.0 { "inf" } else { "-inf" }.into()
    } else if n.fract() == 0.0 && n.abs() < 1e15 {
        if n == 0.0 && n.is_sign_negative() {
            "-0".into()
        } else {
            format!("{}", n as i64)
        }
    } else {
        format!("{n}")
    }
}

/// Array part (keys `1..`) and a linear hash part.
#[derive(Default)]
struct Tab {
    arr: Vec<V>,
    hash: Vec<(V, V)>,
}

impl Tab {
    fn get(&self, k: &V) -> V {
        if let V::Num(n) = k {
            if n.fract() == 0.0 && *n >= 1.0 && (*n as usize) <= self.arr.len() {
                return self.arr[*n as usize - 1].clone();
            }
        }
        self.hash
            .iter()
            .find(|(x, _)| x.raw_eq(k))
            .map_or(V::Nil, |(_, v)| v.clone())
    }
    fn set(&mut self, k: V, v: V) {
        if let V::Num(n) = k {
            if n.fract() == 0.0 && n >= 1.0 {
                let i = n as usize;
                if i <= self.arr.len() {
                    self.arr[i - 1] = v;
                    while matches!(self.arr.last(), Some(V::Nil)) {
                        self.arr.pop();
                    }
                    return;
                }
                if i == self.arr.len() + 1 && !matches!(v, V::Nil) {
                    self.arr.push(v);
                    // Migrate following keys from the hash part.
                    loop {
                        let next = V::Num((self.arr.len() + 1) as f64);
                        match self.hash.iter().position(|(x, _)| x.raw_eq(&next)) {
                            Some(p) => {
                                let (_, val) = self.hash.remove(p);
                                self.arr.push(val);
                            }
                            None => break,
                        }
                    }
                    return;
                }
            }
        }
        match self.hash.iter().position(|(x, _)| x.raw_eq(&k)) {
            Some(p) if matches!(v, V::Nil) => {
                self.hash.remove(p);
            }
            Some(p) => self.hash[p].1 = v,
            None if matches!(v, V::Nil) => {}
            None => self.hash.push((k, v)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NoIc;

impl IcSlot for NoIc {
    const EMPTY: NoIc = NoIc;
}

#[derive(Default)]
struct Stub {
    globals: Tab,
    out: String,
    /// Lines `throw_at` saw where a value was raised.
    raised_lines: Vec<u32>,
}

fn err(msg: impl AsRef<str>) -> V {
    V::s(msg.as_ref().as_bytes())
}

impl CompileTarget for Stub {
    fn str_const(s: &[u8]) -> V {
        V::s(s)
    }
    fn proto_data(_: &FuncInfo<'_>) {}
}

impl Lang for Stub {
    type Value = V;
    type Ic = NoIc;
    type ProtoData = ();

    fn num(v: &V) -> Option<f64> {
        match v {
            V::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn from_num(n: f64) -> V {
        V::Num(n)
    }
    fn from_bool(b: bool) -> V {
        V::Bool(b)
    }
    fn is_nil(v: &V) -> bool {
        matches!(v, V::Nil)
    }
    fn arith_slow(&mut self, _: &mut Thread<Stub>, op: ArithOp, a: V, b: V) -> Result<V, V> {
        Err(err(format!(
            "attempt to perform arithmetic ({op:?}) on {} and {}",
            a.text(),
            b.text()
        )))
    }
    fn neg_slow(&mut self, _: &mut Thread<Stub>, a: V) -> Result<V, V> {
        Err(err(format!("attempt to negate {}", a.text())))
    }
    fn compare_slow(&mut self, _: &mut Thread<Stub>, op: CmpOp, a: V, b: V) -> Result<V, V> {
        Ok(V::Bool(match (op, &a, &b) {
            (CmpOp::Eq, _, _) => a.raw_eq(&b),
            (CmpOp::Ne, _, _) => !a.raw_eq(&b),
            (CmpOp::Lt, V::Str(x), V::Str(y)) => x < y,
            (CmpOp::Le, V::Str(x), V::Str(y)) => x <= y,
            _ => {
                return Err(err(format!(
                    "attempt to compare {} with {}",
                    a.text(),
                    b.text()
                )))
            }
        }))
    }
    fn truthy(v: &V) -> Option<bool> {
        Some(!matches!(v, V::Nil | V::Bool(false)))
    }
    fn len_slow(&mut self, _: &mut Thread<Stub>, v: V) -> Result<V, V> {
        match &v {
            V::Str(s) => Ok(V::Num(s.len() as f64)),
            V::Table(t) => Ok(V::Num(t.borrow().arr.len() as f64)),
            _ => Err(err(format!("attempt to get length of {}", v.text()))),
        }
    }
    fn concat(&mut self, th: &mut Thread<Stub>, first: usize, n: usize) -> Result<V, V> {
        let mut s = Vec::new();
        for i in first..first + n {
            match th.slot(i) {
                V::Str(x) => s.extend_from_slice(x),
                V::Num(x) => s.extend_from_slice(fmt_num(*x).as_bytes()),
                v => return Err(err(format!("attempt to concatenate {}", v.text()))),
            }
        }
        Ok(V::Str(Rc::new(s)))
    }
    fn get_index_slow(&mut self, _: &mut Thread<Stub>, obj: V, key: V) -> Result<V, V> {
        match &obj {
            V::Table(t) => Ok(t.borrow().get(&key)),
            _ => Err(err(format!(
                "attempt to index {} with {}",
                obj.text(),
                key.text()
            ))),
        }
    }
    fn set_index_slow(&mut self, _: &mut Thread<Stub>, obj: V, key: V, val: V) -> Result<(), V> {
        match &obj {
            V::Table(t) => {
                t.borrow_mut().set(key, val);
                Ok(())
            }
            _ => Err(err(format!(
                "attempt to index {} with {}",
                obj.text(),
                key.text()
            ))),
        }
    }
    fn get_field_slow(
        &mut self,
        th: &mut Thread<Stub>,
        obj: V,
        name: &V,
        _: &std::cell::Cell<NoIc>,
    ) -> Result<V, V> {
        self.get_index_slow(th, obj, name.clone())
    }
    fn set_field_slow(
        &mut self,
        th: &mut Thread<Stub>,
        obj: V,
        name: &V,
        val: V,
        _: &std::cell::Cell<NoIc>,
    ) -> Result<(), V> {
        self.set_index_slow(th, obj, name.clone(), val)
    }
    fn get_global_slow(
        &mut self,
        _: &mut Thread<Stub>,
        name: &V,
        _: &std::cell::Cell<NoIc>,
    ) -> Result<V, V> {
        Ok(self.globals.get(name))
    }
    fn set_global_slow(
        &mut self,
        _: &mut Thread<Stub>,
        name: &V,
        val: V,
        _: &std::cell::Cell<NoIc>,
    ) -> Result<(), V> {
        self.globals.set(name.clone(), val);
        Ok(())
    }
    fn new_cell(&mut self, v: V) -> V {
        V::Cell(Rc::new(RefCell::new(v)))
    }
    fn cell_get(cell: &V) -> V {
        match cell {
            V::Cell(c) => c.borrow().clone(),
            _ => V::Nil,
        }
    }
    fn cell_set(cell: &V, v: V) {
        if let V::Cell(c) = cell {
            *c.borrow_mut() = v;
        }
    }
    fn new_closure(&mut self, c: Closure<Stub>) -> V {
        V::Func(Rc::new(c))
    }
    fn callee(v: &V) -> Callee<'_, Stub> {
        match v {
            V::Func(c) => Callee::Closure(c),
            V::Native(_) => Callee::Native,
            _ => Callee::Other,
        }
    }
    fn call_native(&mut self, th: &mut Thread<Stub>, call: NativeCall) -> Result<NativeRet, V> {
        let V::Native(f) = th.slot(call.func) else {
            unreachable!()
        };
        let f = *f;
        f(self, th, call)
    }
    fn ext_len(op: u8, _: u32) -> usize {
        extops::ext_len(op)
    }
    fn ext(&mut self, th: &mut Thread<Stub>, cx: ExtCtx<'_, Stub>) -> Result<ExtFlow<V>, V> {
        let i = cx.insn;
        let r = |x: usize| cx.base + x;
        match i.opcode() {
            extops::NEW_TABLE => th.set_slot(r(i.a()), V::table()),
            extops::SET_LIST => {
                let V::Table(t) = th.slot(r(i.a())).clone() else {
                    unreachable!()
                };
                let n = if i.c() == 0 {
                    th.top() - r(i.b())
                } else {
                    i.c() - 1
                };
                for j in 0..n {
                    let v = th.slot(r(i.b()) + j).clone();
                    t.borrow_mut().set(V::Num((i.aux as usize + j) as f64), v);
                }
            }
            extops::TO_STRING => {
                let s = th.slot(r(i.b())).text();
                th.set_slot(r(i.a()), V::s(s.as_bytes()));
            }
            extops::NEW_CLASS => {
                let t = V::table();
                if let V::Table(tb) = &t {
                    tb.borrow_mut()
                        .set(V::s(b"__name"), cx.proto.consts[i.aux as usize].clone());
                }
                th.set_slot(r(i.a()), t);
            }
            extops::GET_IMPORT => {
                let k = i.aux as usize;
                let mut v = self.globals.get(&cx.proto.consts[k + 1]);
                for n in &cx.proto.consts[k + 2..=k + i.c()] {
                    v = self.get_index_slow(th, v, n.clone())?;
                }
                th.set_slot(r(i.a()), v);
            }
            extops::CLASS_METHOD => {
                let V::Table(t) = th.slot(r(i.a())).clone() else {
                    unreachable!()
                };
                let f = th.slot(r(i.c())).clone();
                t.borrow_mut()
                    .set(cx.proto.consts[i.aux as usize].clone(), f);
            }
            op => return Err(self.vm_error(VmError::BadOp(op))),
        }
        Ok(ExtFlow::Next)
    }
    fn vm_error(&mut self, e: VmError<'_, V>) -> V {
        err(match e {
            VmError::StackOverflow => "stack overflow".to_string(),
            VmError::NotCallable(v) => format!("attempt to call a {} value", v.text()),
            VmError::ForLoop(p, v) => format!("invalid 'for' {p:?} ({})", v.text()),
            VmError::YieldOutside => "attempt to yield".to_string(),
            VmError::BadOp(op) => format!("bad opcode {op}"),
        })
    }
    fn throw_at(&mut self, _: &mut V, at: Site<'_, Stub>) {
        if at.raised {
            self.raised_lines.push(at.line());
        }
    }
}

// ---- natives -----------------------------------------------------------------------------------

fn n_print(s: &mut Stub, th: &mut Thread<Stub>, c: NativeCall) -> Result<NativeRet, V> {
    let line: Vec<String> = th.args(&c).iter().map(V::text).collect();
    s.out += &line.join("\t");
    s.out.push('\n');
    Ok(NativeRet::Return(0))
}

fn n_error(_: &mut Stub, th: &mut Thread<Stub>, c: NativeCall) -> Result<NativeRet, V> {
    Err(th.arg(&c, 0).cloned().unwrap_or_default())
}

fn n_select(_: &mut Stub, th: &mut Thread<Stub>, c: NativeCall) -> Result<NativeRet, V> {
    let args = th.args(&c).to_vec();
    match &args[0] {
        V::Str(s) if s.as_slice() == b"#" => {
            th.push(V::Num((args.len() - 1) as f64));
            Ok(NativeRet::Return(1))
        }
        V::Num(n) => {
            let rest = &args[(*n as usize).min(args.len())..];
            for v in rest {
                th.push(v.clone());
            }
            Ok(NativeRet::Return(rest.len()))
        }
        _ => Err(err("bad select")),
    }
}

fn n_inext(_: &mut Stub, th: &mut Thread<Stub>, c: NativeCall) -> Result<NativeRet, V> {
    let (t, i) = (th.args(&c)[0].clone(), th.args(&c)[1].clone());
    let (V::Table(t), V::Num(i)) = (t, i) else {
        return Err(err("bad inext"));
    };
    let v = t.borrow().get(&V::Num(i + 1.0));
    if matches!(v, V::Nil) {
        th.push(V::Nil);
        return Ok(NativeRet::Return(1));
    }
    th.push(V::Num(i + 1.0));
    th.push(v);
    Ok(NativeRet::Return(2))
}

fn n_ipairs(_: &mut Stub, th: &mut Thread<Stub>, c: NativeCall) -> Result<NativeRet, V> {
    let t = th.args(&c)[0].clone();
    th.push(V::Native(n_inext));
    th.push(t);
    th.push(V::Num(0.0));
    Ok(NativeRet::Return(3))
}

fn n_identity(_: &mut Stub, th: &mut Thread<Stub>, c: NativeCall) -> Result<NativeRet, V> {
    let t = th.args(&c)[0].clone();
    th.push(t);
    Ok(NativeRet::Return(1))
}

fn stub() -> Stub {
    let mut s = Stub::default();
    for (name, f) in [
        ("print", n_print as NativeFn),
        ("error", n_error),
        ("select", n_select),
        ("ipairs", n_ipairs),
    ] {
        s.globals.set(V::s(name.as_bytes()), V::Native(f));
    }
    let table = V::table();
    if let V::Table(t) = &table {
        t.borrow_mut().set(V::s(b"freeze"), V::Native(n_identity));
    }
    s.globals.set(V::s(b"table"), table);
    s
}

fn compile(src: &str) -> Rc<Proto<Stub>> {
    compile_source::<Stub>(src.as_bytes(), "test").unwrap_or_else(|e| panic!("{src}\n-> {e}"))
}

/// Run a chunk: its results, or the thrown value.
fn exec(s: &mut Stub, src: &str) -> Result<Vec<V>, V> {
    let f = V::Func(Rc::new(Closure {
        proto: compile(src),
        upvals: Box::new([]),
    }));
    let mut th = Thread::new();
    let r = call(s, &mut th, f, &[])?;
    let v = th.rets(r).to_vec();
    th.pop_rets(r);
    Ok(v)
}

/// What a chunk prints.
fn run(src: &str) -> String {
    let mut s = stub();
    if let Err(e) = exec(&mut s, src) {
        panic!("{src}\nthrew {}\nafter output:\n{}", e.text(), s.out);
    }
    s.out
}

#[track_caller]
fn check(src: &str, expect: &str) {
    assert_eq!(run(src), expect, "{src}");
}

// ---- conformance scripts -----------------------------------------------------------------------

/// Extension ops are not checked by `Builder::finish`; check their register operands here.
fn check_ext_regs(p: &Proto<Stub>, path: &str) {
    for (pc, i) in p.insns() {
        if !i.is_ext() {
            continue;
        }
        let op = i.opcode();
        assert!(
            extops::name(op).is_some(),
            "{path}: unknown extension op {op} at {pc}"
        );
        let mut regs = vec![i.a()];
        match op {
            extops::SET_LIST | extops::TO_STRING => regs.push(i.b()),
            extops::CLASS_METHOD => regs.push(i.c()),
            extops::GET_PRIVATE | extops::SET_PRIVATE => regs.extend([i.b(), i.c()]),
            extops::NEW_CLASS if i.b() != extops::NO_SUPER as usize => regs.push(i.b()),
            extops::GET_IMPORT => assert!(
                i.aux as usize + i.c() < p.consts.len(),
                "{path}: import constants out of range at {pc}"
            ),
            _ => {}
        }
        let public_method = op == extops::CLASS_METHOD && i.b() == extops::VIS_PUBLIC as usize;
        if op == extops::NEW_CLASS || public_method {
            assert!(
                (i.aux as usize) < p.consts.len(),
                "{path}: constant out of range at {pc}"
            );
        }
        for r in regs {
            assert!(
                r < p.max_stack as usize,
                "{path}: register {r} past the frame at {pc}"
            );
        }
    }
    for c in p.protos.iter() {
        check_ext_regs(c, path);
    }
}

#[test]
fn conformance_scripts_compile() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance");
    let mut failures = Vec::new();
    let mut n = 0;
    for e in std::fs::read_dir(&dir).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "luau") {
            continue;
        }
        n += 1;
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        let src = std::fs::read(&p).unwrap();
        match compile_source::<Stub>(&src, &name) {
            Ok(proto) => check_ext_regs(&proto, &name),
            Err(e) => failures.push(format!("{name}:{}: {}", e.line, e.msg)),
        }
    }
    assert!(n > 50);
    assert!(
        failures.is_empty(),
        "{} of {n} failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ---- running compiled code ---------------------------------------------------------------------

#[test]
fn arithmetic_and_comparisons() {
    check(
        "local a, b = 7, 2
         print(a + b, a - b, a * b, a / b, a // b, a % b, a ^ b, -a)
         print(-7 % 3, 7 % -3, -7 // 2)
         print(a > b, a < b, a >= 7, b <= 1, a == 7, a ~= 7)
         print('a' < 'b', not nil, not 0, #'abc')",
        "9\t5\t14\t3.5\t3\t1\t49\t-7\n2\t-2\t-4\ntrue\tfalse\ttrue\tfalse\ttrue\tfalse\ntrue\ttrue\tfalse\t3\n",
    );
}

#[test]
fn and_or_short_circuit() {
    check(
        "local n = 0
         local function f(v) n += 1 return v end
         print(f(nil) and f(1), n)
         print(f(false) or f(2), n)
         print(f(1) and f(nil) or f(3), n)
         local x = 5
         x = x > 3 and x or 0
         print(x, nil or false, false and nil)
         if f(1) and (f(false) or f(true)) then print('yes') end
         if not (f(1) and f(nil)) then print('no') end",
        "nil\t1\n2\t3\n3\t6\n5\tfalse\tfalse\nyes\nno\n",
    );
}

#[test]
fn control_flow() {
    check(
        "for i = 1, 6 do
           if i % 3 == 0 then print('fizz', i) elseif i == 1 then print('one') else continue end
         end
         local i = 0
         while true do i += 1 if i > 3 then break end end
         print(i)
         local j = 0
         repeat local k = j * 2; j += 1 until k >= 4
         print(j)
         for x = 10, 1, -4 do print(x) end
         for x = 0, 1, 0.5 do print(x) end
         for x = 1, 0 do print('never') end
         local n = 0
         repeat n += 1 if n < 3 then continue end break until false
         print(n)",
        "one\nfizz\t3\nfizz\t6\n4\n3\n10\n6\n2\n0\n0.5\n1\n3\n",
    );
}

#[test]
fn if_local_and_while_local() {
    check(
        "local function get(k) if k > 0 then return k end return nil end
         if local v = get(0) then print('a', v) elseif local w = get(2) then print('b', w) else print('c') end
         local n = 3
         while local v = get(n) do print(v) n -= 1 end
         print(if n == 0 then 'zero' elseif n == 1 then 'one' else 'many')
         local y = if local q = get(5) then q * 2 else 0
         print(y)",
        "b\t2\n3\n2\n1\nzero\n10\n",
    );
}

#[test]
fn closures_capture_per_iteration() {
    check(
        "local fs = {}
         for i = 1, 3 do fs[i] = function() return i end end
         print(fs[1](), fs[2](), fs[3]())
         local gs = {}
         for i = 1, 3 do local j = i gs[i] = function() j += 10 return j end end
         print(gs[1](), gs[1](), gs[2]())
         local hs = {}
         for i = 1, 3 do i *= 2 hs[#hs + 1] = function() return i end end
         print(#hs, hs[1](), hs[3]())
         local ks = {}
         for _, v in ipairs({'a', 'b'}) do ks[#ks + 1] = function() v ..= '!' return v end end
         print(ks[1](), ks[1](), ks[2]())
         local w, ws = 0, {}
         while w < 2 do w += 1 local c = w ws[w] = function() c += 100 return c end end
         print(ws[1](), ws[2]())",
        "1\t2\t3\n11\t21\t12\n3\t2\t6\na!\ta!!\tb!\n101\t102\n",
    );
}

#[test]
fn shared_upvalues_and_recursion() {
    check(
        "local function counter()
           local n = 0
           return function() n += 1 return n end, function() return n end
         end
         local inc, get = counter()
         inc() inc()
         print(get())
         local function fib(n) if n < 2 then return n end return fib(n - 1) + fib(n - 2) end
         print(fib(20))
         local x = 1
         local function outer() return function() x = x + 1 return x end end
         print(outer()(), outer()(), x)",
        "2\n6765\n2\t3\t3\n",
    );
}

#[test]
fn multret_and_varargs() {
    check(
        "local function f(...) return ... end
         local function count(...) return select('#', ...) end
         print(f(1, 2, 3))
         print((f(1, 2, 3)))
         local a, b, c, d = f(1, 2)
         print(a, b, c, d)
         print(count(f(nil, nil)), count(f(1), f(2)), count(...))
         local t = {f(1, 2, 3)}
         local u = {f(1, 2, 3), 10}
         print(#t, #u, u[2])
         print(f(1, f(2, 3)))
         local x, y = (f(4, 5))
         print(x, y)
         local function g(a, ...) local n = select('#', ...) return a, n, ... end
         print(g(1, 2, 3))
         print(select(2, 'a', 'b', 'c'))",
        "1\t2\t3\n1\n1\t2\tnil\tnil\n2\t2\t0\n3\t2\t10\n1\t2\t3\n4\tnil\n1\t2\t2\t3\nb\tc\n",
    );
}

#[test]
fn tail_calls_do_not_grow_the_stack() {
    check(
        "local function loop(n, acc) if n == 0 then return acc end return loop(n - 1, acc + 1) end
         print(loop(100000, 0))
         local obj = {}
         function obj:down(n) if n == 0 then return 'done' end return self:down(n - 1) end
         print(obj:down(50000))",
        "100000\ndone\n",
    );
}

#[test]
fn tables_and_method_calls() {
    check(
        "local obj = {v = 5, ['k'] = 1, [3] = 'three', 'one', 'two'}
         function obj:get(x) return self.v + x end
         function obj.static(x) return x * 2 end
         print(obj:get(1), obj.static(4), obj[1], obj[2], obj[3], obj.k)
         local big = {}
         for i = 1, 40 do big[i] = i end
         local copy = {table.unpack and 0 or 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20}
         print(#copy, copy[17], copy[20])
         local s = 'x'
         local nested = {a = {b = {c = s}}}
         print(nested.a.b.c)
         nested.a.b.c = 'y'
         nested['a']['b'].d = 'z'
         print(nested.a.b.c, nested.a.b.d)",
        "6\t8\tone\ttwo\tthree\t1\n20\t17\t20\nx\ny\tz\n",
    );
}

#[test]
fn compound_assignment_evaluates_once() {
    check(
        "local t = {x = 1, s = 'a', n = {m = 2}}
         local calls = 0
         local function get() calls += 1 return t end
         get().x += 5
         get().n.m *= 10
         get()['s'] ..= 'b' .. 'c'
         print(calls, t.x, t.n.m, t.s)
         local keys = 0
         local function key() keys += 1 return 'x' end
         t[key()] -= 1
         print(keys, t.x)
         local v = 2
         v ^= 3
         v //= 3
         v %= 5
         print(v)
         g = 1
         g += 1
         print(g)
         local up = 1
         local function bump() up += 1 end
         bump() bump()
         print(up)",
        "3\t6\t20\tabc\n1\t5\n2\n2\n3\n",
    );
}

#[test]
fn assignment_order() {
    check(
        "local a, b = 1, 2
         a, b = b, a
         print(a, b)
         local t = {}
         local i = 1
         i, t[i] = 2, 'x'
         print(i, t[1], t[2])
         local x, y, z = 1
         print(x, y, z)
         x, y = (function() return 7, 8, 9 end)()
         print(x, y)",
        "2\t1\n2\tx\tnil\n1\tnil\tnil\n7\t8\n",
    );
}

#[test]
fn strings_concat_and_interpolation() {
    check(
        "local x, y = 'b', 3
         print('a' .. x .. 'c' .. y)
         print(`a{1 + 1}b{x}c{'lit'}{y * 2}`)
         print(`{x}`, `plain`, `{nil}-{true}`)
         local s = 'q'
         s = s .. s .. s
         print(s)",
        "abc3\na2bbclit6\nb\tplain\tnil-true\nqqq\n",
    );
}

#[test]
fn generic_for() {
    check(
        "local t = {10, 20, 30}
         for i, v in ipairs(t) do print(i, v) end
         local function range(n)
           return function(_, i) if i < n then return i + 1 end return nil end, nil, 0
         end
         local sum = 0
         for i in range(4) do if i == 2 then continue end sum += i end
         print(sum)
         for a, b, c, d in function(_, i) if not i then return 1, 2, 3, 4 end return nil end do print(a, b, c, d) end",
        "1\t10\n2\t20\n3\t30\n8\n1\t2\t3\t4\n",
    );
}

#[test]
fn constant_folding() {
    let p = compile("local x = 2 * 3 + 1 local s = 'a' .. 'b' const k = x * 2 return x, s, k, -0, 0/0, 2^10, 7 // 2, 7 % -3, k > 10");
    let arith = p
        .insns()
        .filter(|(_, i)| {
            matches!(
                i.op(),
                Some(Op::Add | Op::Mul | Op::MulK | Op::AddK | Op::Concat | Op::Pow | Op::Lt)
            )
        })
        .count();
    assert_eq!(arith, 0, "{}", p.disassemble());
    let mut s = stub();
    let v = exec(
        &mut s,
        "local z = 0 * -1 local nan = 0/0 return 1/z, nan ~= nan, -0 == 0, 1/-0",
    )
    .unwrap();
    let t: Vec<String> = v.iter().map(V::text).collect();
    assert_eq!(t, ["-inf", "true", "true", "-inf"]);
    check(
        "local x = 2 * 3 + 1 const k = x * 2 print(x, k, 7 // 2, 7 % -3, 2^10, 'a' .. 'b')",
        "7\t14\t3\t-2\t1024\tab\n",
    );
}

#[test]
fn exports_are_collected() {
    let mut s = stub();
    let v = exec(
        &mut s,
        "export local x = 1
         export function f() return x + 1 end
         x = 5
         export const k = 'c'",
    )
    .unwrap();
    let V::Table(t) = &v[0] else {
        panic!("exports are not a table")
    };
    let t = t.borrow();
    assert_eq!(t.get(&V::s(b"x")).text(), "5");
    assert_eq!(t.get(&V::s(b"k")).text(), "c");
    assert!(matches!(t.get(&V::s(b"f")), V::Func(_)));
}

#[test]
fn classes_build_through_extension_ops() {
    check(
        "local class C
           public x
           function get() return C end
           function twice(v) return v * 2 end
         end
         print(C.__name, C.twice(4), C.get() == C)",
        "C\t8\ttrue\n",
    );
}

#[test]
fn errors_carry_lines() {
    let mut s = stub();
    let e = exec(&mut s, "local t = nil\n\nlocal x = 1\nprint(t.y)\n").unwrap_err();
    assert!(e.text().contains("attempt to index"), "{}", e.text());
    assert_eq!(s.raised_lines, [4]);
    let mut s = stub();
    exec(&mut s, "local function f()\n  error('boom')\nend\nf()\n").unwrap_err();
    assert_eq!(s.raised_lines, [2]);
}

#[test]
fn compile_errors() {
    let e = compile_source::<Stub>(b"repeat if x then continue end local y = 1 until y", "t")
        .err()
        .unwrap();
    assert!(
        e.msg
            .contains("Local y used in the repeat..until condition is undefined"),
        "{}",
        e.msg
    );
    let many: String = (0..300).map(|i| format!("local v{i} = {i}\n")).collect();
    let e = compile_source::<Stub>(many.as_bytes(), "t").err().unwrap();
    assert!(e.msg.contains("Out of registers"), "{}", e.msg);
}

#[test]
fn far_branches() {
    // A branch over more than 32K words: compiled with inverted conditions and `JumpX`.
    let mut src = String::from("local t = {0}\nlocal n = 0\nfor i = 1, 2 do\n  if i == 2 then\n");
    for _ in 0..9000 {
        src += "    t[1] = t[1] + 1\n";
    }
    src += "  else n = n + 1 end\n  while n < 3 do n += 1 end\nend\nprint(t[1], n)\n";
    let p = compile(&src);
    assert!(p.insns().any(|(_, i)| i.op() == Some(Op::JumpX)));
    assert_eq!(run(&src), "9000\t3\n");
}

#[test]
fn every_instruction_has_a_line() {
    let p = compile("local a = 1\nlocal function f(x)\n  return x + a\nend\nprint(f(2))\n");
    for (pc, _) in p.insns() {
        assert!(p.line_at(pc) > 0, "pc {pc}\n{}", p.disassemble());
    }
    assert_eq!(p.protos[0].line_at(0), 3);
}
