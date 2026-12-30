#![allow(dead_code)]

use lumen_luau::obj::table;
use lumen_luau::{LResult, Runtime, Value};

pub fn rt() -> Runtime {
    Runtime::new()
}

pub fn s(x: impl AsRef<[u8]>) -> Value {
    Value::str(x)
}

pub fn n(x: f64) -> Value {
    Value::Num(x)
}

/// The value at a dotted global path (`string.find`).
pub fn global(rt: &Runtime, path: &str) -> Value {
    let mut parts = path.split('.');
    let mut v = rt.get_global(parts.next().unwrap());
    for p in parts {
        v = match &v {
            Value::Table(g) => table(g).get_str(p.as_bytes()),
            _ => panic!("{path}: not a table"),
        };
    }
    v
}

pub fn call(rt: &mut Runtime, path: &str, args: &[Value]) -> LResult<Vec<Value>> {
    let f = global(rt, path);
    rt.call(&f, args)
}

pub fn ok(rt: &mut Runtime, path: &str, args: &[Value]) -> Vec<Value> {
    call(rt, path, args).unwrap_or_else(|e| panic!("{path}: {}", e.message()))
}

pub fn ok1(rt: &mut Runtime, path: &str, args: &[Value]) -> Value {
    ok(rt, path, args).into_iter().next().unwrap_or(Value::Nil)
}

pub fn err(rt: &mut Runtime, path: &str, args: &[Value]) -> String {
    match call(rt, path, args) {
        Ok(v) => panic!("{path}: expected an error, got {v:?}"),
        Err(e) => e.message(),
    }
}

pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => x == y || (x.is_nan() && y.is_nan()),
        _ => a.raw_eq(b),
    }
}

#[track_caller]
pub fn check(got: &[Value], want: &[Value]) {
    assert!(
        got.len() == want.len() && got.iter().zip(want).all(|(a, b)| same(a, b)),
        "got {got:?}, want {want:?}"
    );
}

/// The bytes of a string value.
#[track_caller]
pub fn bytes(v: &Value) -> Vec<u8> {
    match v {
        Value::Str(s) => s.as_bytes().to_vec(),
        o => panic!("not a string: {o:?}"),
    }
}

#[track_caller]
pub fn text(v: &Value) -> String {
    String::from_utf8(bytes(v)).unwrap()
}

/// Run `f` on a thread with a stack of `bytes`.
#[allow(dead_code)]
pub fn on_stack<R: Send + 'static>(bytes: usize, f: impl FnOnce() -> R + Send + 'static) -> R {
    let thread = std::thread::Builder::new().stack_size(bytes).spawn(f).unwrap();
    thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
