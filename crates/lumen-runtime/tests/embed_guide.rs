//! The event-loop examples of `docs/embedding.md`. The guide quotes this file verbatim
//! (`crates/lumen-bind/tests/docs_sync.rs` checks it).

use lumen_js::embed::SendError;
use lumen_os::access::Access;
use lumen_runtime::{Completion, ConsoleOut, Embedding, RealmExit, Runtime, SharedWriter};
use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Default)]
struct Lines(Rc<RefCell<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.borrow()).into_owned()
    }
}

fn runtime_with_console() -> (Runtime, Lines) {
    let mut runtime = Runtime::new();
    let console = Lines::default();
    runtime.engine().ctx().op_state().put(ConsoleOut {
        out: Box::new(console.clone()),
        err: Box::new(Lines::default()),
    });
    (runtime, console)
}

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn eval_runs_the_loop_to_quiescence() {
    on_big_stack(|| {
        let (mut runtime, console) = runtime_with_console();
        let completion = runtime
            .eval(
                "setTimeout(() => console.log('timer'), 10);
                 Promise.resolve().then(() => console.log('microtask'));
                 console.log('sync');",
            )
            .unwrap();
        assert!(matches!(completion, Completion::Value(_)));
        assert_eq!(console.text(), "sync\nmicrotask\ntimer\n");
    });
}

#[test]
fn an_uncaught_error_is_the_completion() {
    on_big_stack(|| {
        let (mut runtime, _) = runtime_with_console();
        let completion = runtime.eval("setTimeout(() => { throw new TypeError('late'); }, 1);").unwrap();
        match completion {
            Completion::Throw { name, message } => {
                assert_eq!(name, "TypeError");
                assert_eq!(message, "late");
            }
            Completion::Value(_) => panic!("the error was swallowed"),
        }
    });
}

#[lumen_bind::module(name = "host")]
pub mod host {
    use super::*;

    #[op(async)]
    pub fn slow_square(x: f64) -> Result<f64, SendError> {
        std::thread::sleep(Duration::from_millis(20));
        if x < 0.0 {
            return Err(SendError::new("RangeError", "negative input"));
        }
        Ok(x * x)
    }
}

#[test]
fn async_natives_settle_through_the_loop() {
    on_big_stack(|| {
        let (mut runtime, console) = runtime_with_console();
        assert!(runtime.engine().define_module::<host::Module>().is_ok());
        runtime
            .eval(
                "host.slow_square(7).then(v => console.log('ok', v));
                 host.slow_square(-1).catch(e => console.log(e.name, e.message));",
            )
            .unwrap();
        let output = console.text();
        assert!(output.contains("ok 49\n"), "{output}");
        assert!(output.contains("RangeError negative input\n"), "{output}");
    });
}

#[test]
fn drive_the_loop_yourself() {
    on_big_stack(|| {
        let (mut runtime, console) = runtime_with_console();
        let _ = runtime.engine().eval_value("setTimeout(() => console.log('tick'), 30)");

        let status = runtime.run_until_idle();
        assert!(!status.idle && !status.halted);
        let wait = status.next_timer_ms.expect("a timer is pending");
        assert!(wait > 0.0 && wait <= 30.0);

        std::thread::sleep(Duration::from_millis(40));
        let status = runtime.run_until_idle();
        assert!(status.idle);
        assert_eq!(console.text(), "tick\n");
    });
}

struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn embedding(stdout: Arc<Mutex<Vec<u8>>>) -> Embedding {
    Embedding {
        argv: vec!["host".into(), "program.cjs".into()],
        env: Vec::new(),
        cwd: std::env::temp_dir(),
        stdin: Box::new(std::io::empty()),
        stdout: SharedWriter::new(Capture(stdout)),
        stderr: SharedWriter::new(std::io::sink()),
        interrupt: Arc::new(AtomicBool::new(false)),
        live_object_limit: None,
        spawner: None,
        access: Access::full(),
    }
}

#[test]
fn an_embedded_realm_cannot_exit_the_host() {
    let stdout = Arc::new(Mutex::new(Vec::new()));
    let sink = stdout.clone();
    let exit = on_big_stack(move || {
        let mut runtime = Runtime::new_embedded(embedding(sink));
        runtime.run_embedded_source("program.cjs", "console.log('before'); process.exit(3);")
    });
    assert_eq!(exit, RealmExit::Exited(3));
    assert_eq!(String::from_utf8_lossy(&stdout.lock().unwrap()), "before\n");
}

#[test]
fn stop_an_embedded_realm_from_another_thread() {
    let (handle_tx, handle_rx) = std::sync::mpsc::channel();
    let realm = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut runtime = Runtime::new_embedded(embedding(Arc::default()));
            handle_tx.send(runtime.terminator().unwrap()).unwrap();
            runtime.run_embedded_source("program.cjs", "for (;;) {}")
        })
        .unwrap();

    let terminator = handle_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    terminator.terminate();
    assert_eq!(realm.join().unwrap(), RealmExit::Terminated);
}

#[test]
fn bound_a_realm_by_live_objects() {
    let exit = on_big_stack(|| {
        let mut config = embedding(Arc::default());
        config.live_object_limit = Some(200_000);
        let mut runtime = Runtime::new_embedded(config);
        runtime.run_embedded_source("program.cjs", "const keep = []; for (;;) keep.push({});")
    });
    assert_eq!(exit, RealmExit::HeapLimit);
}
