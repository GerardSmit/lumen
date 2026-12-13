use std::cell::RefCell;

use lumen_vm::bytecode::{Closure, Lang};

use super::*;
use crate::metadata::Universe;

type Waiter = Rc<dyn Fn(&mut Runtime)>;

#[derive(Default)]
struct Mock {
    done: RefCell<HashMap<i32, R<Value>>>,
    waiters: RefCell<HashMap<i32, Vec<Waiter>>>,
    next: RefCell<i32>,
}

fn id(v: &Value) -> i32 {
    v.as_i4().expect("task id")
}

impl Mock {
    fn fresh(&self) -> i32 {
        let mut n = self.next.borrow_mut();
        *n += 1;
        *n
    }

    fn finish(&self, rt: &mut Runtime, task: i32, r: R<Value>) {
        self.done.borrow_mut().insert(task, r);
        let waiters = self.waiters.borrow_mut().remove(&task).unwrap_or_default();
        for w in waiters {
            w(rt);
        }
    }

    fn result(&self, task: i32) -> Option<R<Value>> {
        self.done.borrow().get(&task).cloned()
    }
}

impl Tasks for Mock {
    fn is_completed(&self, _: &mut Runtime, t: &Value, _: AwaitKind) -> R<bool> {
        Ok(self.done.borrow().contains_key(&id(t)))
    }

    fn outcome(&self, _: &mut Runtime, t: &Value, _: AwaitKind) -> R<Value> {
        self.done.borrow().get(&id(t)).cloned().expect("completed")
    }

    fn on_completed(&self, _: &mut Runtime, t: &Value, _: AwaitKind, k: Waiter) -> R<()> {
        self.waiters.borrow_mut().entry(id(t)).or_default().push(k);
        Ok(())
    }

    fn completed(&self, _: &mut Runtime, _: &Shape, v: Value) -> R<Value> {
        let t = self.fresh();
        self.done.borrow_mut().insert(t, Ok(v));
        Ok(Value::i4(t))
    }

    fn faulted(&self, _: &mut Runtime, _: &Shape, e: Value) -> R<Value> {
        let t = self.fresh();
        self.done.borrow_mut().insert(t, Err(e));
        Ok(Value::i4(t))
    }

    fn pending(&self, _: &mut Runtime, _: &Shape) -> R<Value> {
        Ok(Value::i4(self.fresh()))
    }

    fn set_result(&self, rt: &mut Runtime, t: &Value, _: &Shape, v: Value) -> R<()> {
        self.finish(rt, id(t), Ok(v));
        Ok(())
    }

    fn set_exception(&self, rt: &mut Runtime, t: &Value, _: &Shape, e: Value) -> R<()> {
        self.finish(rt, id(t), Err(e));
        Ok(())
    }
}

fn setup() -> (Runtime, Rc<Mock>) {
    let mut rt = Runtime::new(Universe::new());
    let mock = Rc::new(Mock::default());
    rt.asy.tasks = mock.clone();
    (rt, mock)
}

fn shape() -> Shape {
    Shape { asm: AsmId(0), ret: SigType::Void, has_result: true }
}

fn func(rt: &mut Runtime, b: Builder<Runtime>) -> Value {
    let p = b.finish(CilProto { method: MethodId(0), lookups: Vec::new(), eh: Default::default() }).expect("proto");
    rt.new_closure(Closure { proto: Rc::new(p), upvals: Box::new([]) })
}

/// `body(t) { return await t; }`
fn await_body(rt: &mut Runtime) -> Value {
    let mut b = Builder::<Runtime>::new("await_body", 1, false);
    b.ext(extops::AWAIT, 1, 0, 0);
    b.aux(AwaitKind::Task as u32);
    b.abc(Op::Return, 1, 2, 0);
    b.reserve(4);
    func(rt, b)
}

/// `outer(t) { return inner(t); }` where `inner` is `await_body`: both frames park together.
fn nested_body(rt: &mut Runtime) -> Value {
    let inner = await_body(rt);
    let mut b = Builder::<Runtime>::new("outer", 1, false);
    let k = b.konst(inner);
    b.load_k(1, k);
    b.abc(Op::Move, 2, 0, 0);
    b.abc(Op::Call, 1, 2, 2);
    b.abc(Op::Return, 1, 2, 0);
    b.reserve(6);
    func(rt, b)
}

fn str_of(v: &Value) -> String {
    match v {
        Value::Str(s) => s.as_str().to_string(),
        other => format!("{other:?}"),
    }
}

#[test]
fn await_on_a_completed_task_continues_inline() {
    let (mut rt, mock) = setup();
    mock.done.borrow_mut().insert(100, Ok(Value::i4(41)));
    let body = await_body(&mut rt);
    let task = start(&mut rt, body, &[Value::i4(100)], shape()).unwrap();
    assert!(matches!(mock.result(id(&task)), Some(Ok(v)) if v.as_i4() == Some(41)));
    assert!(mock.waiters.borrow().is_empty());
}

#[test]
fn await_on_a_pending_task_parks_and_resumes_with_its_result() {
    let (mut rt, mock) = setup();
    let body = await_body(&mut rt);
    let task = start(&mut rt, body, &[Value::i4(7)], shape()).unwrap();
    assert!(mock.result(id(&task)).is_none());
    assert_eq!(mock.waiters.borrow().get(&7).map(Vec::len), Some(1));
    mock.finish(&mut rt, 7, Ok(Value::i4(42)));
    assert!(matches!(mock.result(id(&task)), Some(Ok(v)) if v.as_i4() == Some(42)));
}

#[test]
fn a_failed_await_throws_at_the_suspension_and_faults_the_task() {
    let (mut rt, mock) = setup();
    let body = await_body(&mut rt);
    let task = start(&mut rt, body, &[Value::i4(7)], shape()).unwrap();
    mock.finish(&mut rt, 7, Err(Value::str("boom")));
    assert!(matches!(mock.result(id(&task)), Some(Err(e)) if str_of(&e) == "boom"));
}

#[test]
fn a_suspension_parks_every_frame_of_the_coroutine() {
    let (mut rt, mock) = setup();
    let body = nested_body(&mut rt);
    let task = start(&mut rt, body, &[Value::i4(9)], shape()).unwrap();
    assert!(mock.result(id(&task)).is_none());
    mock.finish(&mut rt, 9, Ok(Value::i4(5)));
    assert!(matches!(mock.result(id(&task)), Some(Ok(v)) if v.as_i4() == Some(5)));
}

#[test]
fn awaiting_without_a_coroutine_runs_the_queue_until_the_task_completes() {
    let (mut rt, mock) = setup();
    let body = await_body(&mut rt);
    let m = mock.clone();
    rt.enqueue(Box::new(move |rt| {
        m.finish(rt, 3, Ok(Value::i4(99)));
        Ok(())
    }));
    let th = rt.th;
    // SAFETY: the main thread, not running.
    let v = lumen_vm::bytecode::call1(&mut rt, unsafe { &mut *th }, body.clone(), &[Value::i4(3)]).unwrap();
    assert_eq!(v.as_i4(), Some(99));

    let err = lumen_vm::bytecode::call1(&mut rt, unsafe { &mut *th }, body, &[Value::i4(4)]).unwrap_err();
    assert!(str_of(&err).contains("deadlock"));
}

#[test]
fn the_queue_runs_in_order_and_reports_a_deadlock() {
    let (mut rt, _) = setup();
    let log = Rc::new(RefCell::new(Vec::new()));
    for n in 0..3 {
        let log = log.clone();
        rt.enqueue(Box::new(move |_| {
            log.borrow_mut().push(n);
            Ok(())
        }));
    }
    let seen = log.clone();
    assert!(rt.run_until(move |_| seen.borrow().len() == 2).unwrap());
    assert_eq!(*log.borrow(), [0, 1]);
    assert_eq!(rt.queued(), 1);
    assert!(!rt.run_until(|_| false).unwrap());
    assert_eq!(*log.borrow(), [0, 1, 2]);
    rt.enqueue(Box::new(|rt| Err(rt.exc(RtExc::Internal("x".into())))));
    assert!(rt.run_until(|_| false).is_err());
}

#[test]
fn a_spawned_thread_runs_from_the_queue_and_resumes_after_its_await() {
    let (mut rt, mock) = setup();
    let body = await_body(&mut rt);
    rt.spawn(body, vec![Value::i4(11)]);
    assert_eq!(rt.queued(), 1);
    rt.run_queue_item().unwrap().unwrap();
    assert_eq!(mock.waiters.borrow().get(&11).map(Vec::len), Some(1));
    mock.finish(&mut rt, 11, Ok(Value::Null));
    assert!(mock.waiters.borrow().is_empty());
}
