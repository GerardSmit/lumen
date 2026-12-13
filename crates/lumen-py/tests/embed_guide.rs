//! The Python examples of `docs/embedding.md`. The guide quotes this file verbatim
//! (`crates/lumen-bind/tests/docs_sync.rs` checks it).

use lumen_common::fastalloc::ClassAlloc;
use lumen_py::bind::{module_object, Obj, Value};
use lumen_py::vm::dict_get_str;
use lumen_py::{Interp, MemPlatform, Output, StdPlatform};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[global_allocator]
static ALLOC: ClassAlloc = ClassAlloc;

#[derive(Default)]
struct Captured {
    out: String,
    err: String,
}

struct Capture(Rc<RefCell<Captured>>);

impl Output for Capture {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().out.push_str(&String::from_utf8_lossy(bytes));
    }

    fn write_stderr(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().err.push_str(&String::from_utf8_lossy(bytes));
    }
}

fn interpreter() -> (Interp, Rc<RefCell<Captured>>) {
    let captured = Rc::new(RefCell::new(Captured::default()));
    let mut it = Interp::new();
    it.set_output(Box::new(Capture(captured.clone())));
    (it, captured)
}

trait Settled<T, E> {
    fn settled(self) -> T;
    fn thrown(self) -> E;
}

impl<T, E> Settled<T, E> for Result<T, E> {
    fn settled(self) -> T {
        match self {
            Ok(value) => value,
            Err(_) => panic!("the call raised"),
        }
    }

    fn thrown(self) -> E {
        match self {
            Ok(_) => panic!("the call returned"),
            Err(error) => error,
        }
    }
}

fn on_big_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(1 << 26)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn run_a_script_and_capture_its_output() {
    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        it.set_argv(&["app".into(), "--fast".into()]);
        let status = it.run_source("import sys\nprint('hello', sys.argv[1:])\n", "<embed>");
        it.flush_out();
        assert_eq!(status, 0);
        assert_eq!(captured.borrow().out, "hello ['--fast']\n");
    });
}

#[test]
fn exit_status_and_uncaught_errors() {
    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        assert_eq!(it.run_source("import sys\nsys.exit(3)\n", "<exit>"), 3);

        let (mut it2, captured2) = interpreter();
        let status = it2.run_source("def f():\n    raise ValueError('boom')\nf()\n", "<fail>");
        assert_eq!(status, 1);
        let err = captured2.borrow().err.clone();
        assert!(err.contains("Traceback (most recent call last)"), "{err}");
        assert!(err.contains("File \"<fail>\", line 2, in f"), "{err}");
        assert!(err.contains("ValueError: boom"), "{err}");
        assert_eq!(captured.borrow().err, "");
    });
}

const LIBRARY: &[(&str, &str)] = &[(
    "/lib/greeter.py",
    "def greet(name, punctuation='!'):\n    return f'Hello, {name}{punctuation}'\n\nclass Counter:\n    def __init__(self):\n        self.n = 0\n    def bump(self):\n        self.n += 1\n        return self.n\n",
)];

fn attribute(it: &mut Interp, module: &Obj, name: &str) -> Value {
    let namespace = it.module_dict(module);
    dict_get_str(&namespace, name).expect("the module defines the name")
}

#[test]
fn import_a_module_and_call_into_it() {
    on_big_stack(|| {
        let platform = MemPlatform::with_table(Box::new(StdPlatform::new()), LIBRARY);
        let mut it = Interp::with_platform(Box::new(platform));
        it.set_path(&["/lib".into()]);

        let module = it.import_module("greeter").settled();
        let greet = attribute(&mut it, &module, "greet");

        let text = it.call(&greet, vec![Value::str("ada")], vec![]).settled();
        assert_eq!(text.as_str(), Some("Hello, ada!"));

        let Value::Obj(keyword) = Value::str("punctuation") else { unreachable!() };
        let text = it
            .call(&greet, vec![Value::str("ada")], vec![(keyword, Value::str("?"))])
            .settled();
        assert_eq!(text.as_str(), Some("Hello, ada?"));
    });
}

#[test]
fn a_python_exception_is_a_value() {
    on_big_stack(|| {
        let (mut it, _) = interpreter();
        assert_eq!(it.run_source("def explode():\n    raise KeyError('missing')\n", "<lib>"), 0);
        let main = it.import_module("__main__").settled();
        let explode = attribute(&mut it, &main, "explode");

        let exception = it.call(&explode, vec![], vec![]).thrown();
        assert!(it.exc_is(&exception, "KeyError"));
        let report = it.format_exception(&exception);
        assert!(report.contains("File \"<lib>\", line 2, in explode"), "{report}");
        assert!(report.ends_with("KeyError: 'missing'\n"), "{report}");
    });
}

#[lumen_bind::module(name = "host")]
pub mod host {
    use lumen_bind::{NativeError, NativeResult};

    #[op]
    pub fn double(x: f64) -> f64 {
        x * 2.0
    }

    #[op]
    pub fn checked_sqrt(x: f64) -> NativeResult<f64> {
        if x < 0.0 {
            return Err(NativeError::value_error("math domain error"));
        }
        Ok(x.sqrt())
    }
}

#[test]
fn natives_declared_with_lumen_bind() {
    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        module_object::<host::Module>(&mut it).settled();
        let status = it.run_source(
            "import host\nprint(host.double(21))\ntry:\n    host.checked_sqrt(-1)\nexcept ValueError as e:\n    print('ValueError:', e)\n",
            "<native>",
        );
        it.flush_out();
        assert_eq!(status, 0);
        assert_eq!(captured.borrow().out, "42.0\nValueError: math domain error\n");
    });
}

#[test]
fn a_native_may_call_back_into_python() {
    #[lumen_bind::module(name = "callbacks")]
    pub mod callbacks {
        use lumen_py::bind::{Interp, Value, R};

        #[op]
        pub fn apply_twice(it: &mut Interp, f: &Value, x: f64) -> R<Value> {
            let once = it.call(f, vec![Value::Float(x)], vec![])?;
            it.call(f, vec![once], vec![])
        }
    }

    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        module_object::<callbacks::Module>(&mut it).settled();
        let status = it.run_source(
            "import callbacks\nprint(callbacks.apply_twice(lambda x: x * 3, 2))\n",
            "<callback>",
        );
        it.flush_out();
        assert_eq!(status, 0);
        assert_eq!(captured.borrow().out, "18.0\n");
    });
}

#[test]
fn memory_budget() {
    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        it.set_heap_limit(64 << 20);
        let status = it.run_source(
            "chunks = []\ntry:\n    while True:\n        chunks.append(bytearray(1 << 20))\nexcept MemoryError:\n    chunks.clear()\n    print('MemoryError')\n",
            "<budget>",
        );
        it.flush_out();
        assert_eq!(status, 0);
        assert_eq!(captured.borrow().out, "MemoryError\n");
    });
}

#[test]
fn interrupt_from_another_thread() {
    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        let handle = it.interrupt_handle();
        let watchdog = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            handle.interrupt();
        });
        let status = it.run_source("while True:\n    pass\n", "<spin>");
        watchdog.join().unwrap();
        assert_eq!(status, 130);
        assert!(it.was_interrupted());
        assert!(captured.borrow().err.contains("KeyboardInterrupt"));
    });
}

#[test]
fn python_threads_run_under_the_gil() {
    on_big_stack(|| {
        let (mut it, captured) = interpreter();
        let status = it.run_source(
            r#"
import threading

total = 0
lock = threading.Lock()

def work():
    global total
    for _ in range(1000):
        with lock:
            total += 1

threads = [threading.Thread(target=work) for _ in range(4)]
for t in threads:
    t.start()
for t in threads:
    t.join()
print(total)
"#,
            "<threads>",
        );
        it.flush_out();
        assert_eq!(status, 0, "{}", captured.borrow().err);
        assert_eq!(captured.borrow().out, "4000\n");
    });
}

#[test]
fn one_interpreter_per_os_thread() {
    let workers: Vec<_> = (0..3)
        .map(|n| {
            std::thread::Builder::new()
                .stack_size(1 << 26)
                .spawn(move || {
                    let (mut it, captured) = interpreter();
                    let status = it.run_source(&format!("print({n} * 10)\n"), "<worker>");
                    it.flush_out();
                    assert_eq!(status, 0);
                    let out = captured.borrow().out.clone();
                    out
                })
                .unwrap()
        })
        .collect();
    let outputs: Vec<String> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(outputs, ["0\n", "10\n", "20\n"]);
}
