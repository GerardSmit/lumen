//! The Luau compiler (source to bytecode through Lumen IR): every conformance script compiles to
//! verified bytecode, and compiled snippets run on the Luau runtime.

use std::cell::RefCell;
use std::rc::Rc;

use lumen_luau::extops;
use lumen_luau::obj::table;
use lumen_luau::{Runtime, Value};
use lumen_vm::bytecode::Proto;

#[test]
fn typed_native_hints_round_trip_in_an_ordinary_bytecode_image() {
    use lumen_luau::debugger::proto_of;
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

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

fn compile(src: &str) -> Rc<Proto<Runtime>> {
    Runtime::new()
        .compile_proto(src.as_bytes(), "=test")
        .unwrap_or_else(|e| panic!("{src}\n-> {}", e.message()))
}

fn exec(rt: &mut Runtime, src: &str, chunk: &str) -> Result<Vec<Value>, String> {
    let f = rt.load(src.as_bytes(), chunk).map_err(|e| e.message())?;
    rt.run_main(f, &[]).map_err(|e| e.message())
}

/// What a chunk prints.
fn run(src: &str) -> String {
    let src = src.to_owned();
    on_big_stack(move || {
        let mut rt = Runtime::new();
        let out = Rc::new(RefCell::new(Vec::<u8>::new()));
        let sink = out.clone();
        rt.output = Box::new(move |bytes| sink.borrow_mut().extend_from_slice(bytes));
        if let Err(e) = exec(&mut rt, &src, "=test") {
            panic!("{src}\nthrew {e}\nafter output:\n{}", String::from_utf8_lossy(&out.borrow()));
        }
        String::from_utf8(out.take()).unwrap()
    })
}

#[track_caller]
fn check(src: &str, expect: &str) {
    assert_eq!(run(src), expect, "{src}");
}

// ---- conformance scripts -----------------------------------------------------------------------

/// Extension ops are not checked by `Builder::finish`; check their register operands here.
fn check_ext_regs(p: &Proto<Runtime>, path: &str) {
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
                "{path}: {}: register {r} past the frame of {} at {pc} ({})\n{}", p.name, p.max_stack, extops::name(op).unwrap_or_default(), p.disassemble()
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
        match Runtime::new().compile_proto(&src, &name) {
            Ok(proto) => check_ext_regs(&proto, &name),
            Err(e) => failures.push(format!("{name}: {}", e.message())),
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
fn constant_folding_keeps_float_semantics() {
    check(
        "local x = 2 * 3 + 1 const k = x * 2 print(x, k, 7 // 2, 7 % -3, 2^10, 'a' .. 'b')
         local z = 0 * -1 local nan = 0/0
         print(1/z, nan ~= nan, -0 == 0, 1/-0)",
        "7\t14\t3\t-2\t1024\tab\n-inf\ttrue\ttrue\t-inf\n",
    );
}

#[test]
fn exports_are_collected() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let v = exec(
            &mut rt,
            "export local x = 1
             export function f() return x + 1 end
             x = 5
             export const k = 'c'",
            "=test",
        )
        .unwrap();
        let Value::Table(t) = &v[0] else { panic!("exports are not a table") };
        let t = table(t);
        assert!(matches!(t.get_str(b"x"), Value::Num(n) if n == 5.0));
        assert!(matches!(t.get_str(b"k"), Value::Str(s) if s.as_bytes() == b"c"));
        assert!(matches!(t.get_str(b"f"), Value::Function(_)));
    });
}

#[test]
fn classes_build_through_extension_ops() {
    check(
        "local class C
           public x
           function get() return C end
           function twice(v) return v * 2 end
         end
         print(C.twice(4), C.get() == C)",
        "8\ttrue\n",
    );
}

#[test]
fn errors_carry_lines() {
    on_big_stack(|| {
        let mut rt = Runtime::new();
        let e = exec(&mut rt, "local t = nil\n\nlocal x = 1\nprint(t.y)\n", "=test").unwrap_err();
        assert!(e.contains("test:4:") && e.contains("attempt to index"), "{e}");
        let mut rt = Runtime::new();
        let e = exec(&mut rt, "local function f()\n  error('boom')\nend\nf()\n", "=test").unwrap_err();
        assert!(e.contains("test:2:") && e.contains("boom"), "{e}");
    });
}

#[test]
fn compile_errors() {
    let e = Runtime::new()
        .compile_proto(b"repeat if x then continue end local y = 1 until y", "=t")
        .err()
        .unwrap();
    assert!(
        e.message().contains("Local y used in the repeat..until condition is undefined"),
        "{}",
        e.message()
    );
}

#[test]
fn large_functions_run() {
    let mut src = String::from("local t = {0}\nlocal n = 0\nfor i = 1, 2 do\n  if i == 2 then\n");
    for _ in 0..9000 {
        src += "    t[1] = t[1] + 1\n";
    }
    src += "  else n = n + 1 end\n  while n < 3 do n += 1 end\nend\nprint(t[1], n)\n";
    assert_eq!(run(&src), "9000\t3\n");
}

#[test]
fn every_instruction_has_a_line() {
    let p = compile("local a = 1\nlocal function f(x)\n  return x + a\nend\nprint(f(2))\n");
    for (pc, _) in p.insns() {
        assert!(p.line_at(pc) > 0, "pc {pc}\n{}", p.disassemble());
    }
}

#[test]
fn nested_calls_in_a_loop_find_registers() {
    check(
        r#"
local env = {}
function env.t() return { "ab", "ac", "b" } end
function env.c(part)
    local out = {}
    for _, v in ipairs(env.t()) do
        if string.sub(v, 1, #part) == part then table.insert(out, string.sub(v, #part + 1)) end
    end
    return out
end
print(table.concat(env.c("a")))
local keys, chord = { a = 1, b = 2 }, {}
for _, entry in ipairs({ { 0, "x", "A" }, { 0, "y", "B" }, { 0, "z", "CC" } }) do
    if #entry[3] == 1 then chord[keys[string.lower(entry[3])]] = entry[2] end
end
print(chord[1], chord[2])
local function three(...) return select('#', ...), ... end
for i = 1, 2 do
    local a, b, c = three(three(i))
    print(a, b, c)
end
"#,
        "bc\nx\ty\n2\t1\t1\n2\t1\t2\n",
    );
}

#[test]
fn a_name_stands_for_its_innermost_local() {
    let src = "local x = 1
        local function f(x) do local x = 3 end local y = x repeat local x = 9 y += x until x == 9 return x, y end
        for x = 5, 5 do assert(x == 5) end
        local g = function() local a = x local x = 7 return a, x, (function() return x end)() end
        do local x = x + 1 assert(x == 2) end
        print(x, f(2)) print(g()) print(x)";
    assert_eq!(run(src), "1\t2\t11\n1\t7\t7\n1\n");
}

/// Every repeated construct takes work in step with the length of the source, and none a place of its own for
/// good.
#[test]
fn much_of_the_same_in_one_block() {
    let repeated = |item: &str| item.repeat(3000);
    let sum = |item: &str| run(&format!("local x = 0 local function f(a, b) return a + b end {} print(x)", repeated(item)));
    assert_eq!(sum("local c = x + 1 x = c "), "3000\n");
    assert_eq!(sum("local function c(a) return a + 1 end x = c(x) "), "3000\n");
    assert_eq!(sum("x = f(f(1, 2), f(f(0, 0), x)) "), "9000\n");
    assert_eq!(sum("local c = f(x, 1) local d = f(c, 1) x = d - c + x "), "3000\n");
    assert_eq!(sum("for k, v in pairs({1}) do x = x + v end "), "3000\n");
    assert_eq!(sum("x = (function() return x end)() + 1 "), "3000\n");
}

#[test]
fn constants_take_no_register() {
    let each = |item: &str| (1..=3000).map(|i| item.replace('~', &i.to_string())).collect::<String>();
    let used = |value: &str, item: &str| run(&format!("local x = 0 {} {} print(x)", each(&format!("local a~ = {value} ")), each(item)));
    assert_eq!(used("~", "x = x + a~ "), "4501500\n");
    assert_eq!(used("'k~'", "x = x + #a~ "), "13893\n");
    assert_eq!(used("nil", "x = a~ "), "nil\n");
    assert_eq!(used("~", "x = (function() return a~ end)() "), "3000\n");
}

#[test]
fn constant_strings_at_the_end_are_joined_before() {
    let long = "'a' .. ".repeat(600);
    let src = format!(
        "print(#({long}'b'))
        local t = setmetatable({{}}, {{__concat = function(a, b) return (type(a) == 'table' and 'T' or a) .. '+' .. (type(b) == 'table' and 'T' or b) end}})
        print(t .. 'a' .. 'b' .. 'c', 'a' .. 'b' .. t, 'a' .. t .. 'b' .. 'c', 1 .. 'a' .. 'b')
        local s = 'x' s ..= 'a' .. 'b' print(s)"
    );
    assert_eq!(run(&src), "601\nT+abc\tab+T\taT+bc\t1ab\nxab\n");
}

#[test]
fn debuggers_see_so_many_variables_at_once() {
    let most = |n: usize| {
        let main = compile(&format!("local first = f() {} print(first)", "local x = f() print(x) ".repeat(n)));
        let locals = &main.debug.locals;
        assert!(locals.iter().all(|l| l.start < l.end));
        let first = locals.iter().find(|l| &*l.name == "first").unwrap();
        assert!(locals.iter().all(|l| l.start <= first.end), "it is read last");
        locals.iter().map(|at| locals.iter().filter(|l| (l.start..l.end).contains(&at.start)).count()).max()
    };
    assert_eq!(most(199), Some(200));
    assert_eq!(most(200), Some(2));
}

/// A runtime that goes when its thread ends finds what the thread kept for it gone.
#[test]
fn a_runtime_can_go_after_what_its_thread_kept() {
    thread_local! {
        static KEPT: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    }
    let ran = std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(|| KEPT.with_borrow_mut(|kept| {
            let rt = kept.insert(Runtime::new());
            exec(rt, "local function f(n) return n + 1 end for i = 1, 20000 do f(i) end", "=test").is_ok()
        }))
        .unwrap()
        .join();
    assert!(ran.unwrap());
}
