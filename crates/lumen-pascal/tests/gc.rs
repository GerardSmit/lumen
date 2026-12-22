use lumen_pascal::obj::{alloc, Obj, ObjKind};
use lumen_pascal::Value;
use lumen_vm::collect::compact::{Workspace, WorkspaceError};
use lumen_vm::heap::Gc;

#[test]
fn pascal_cycles_go_a_part_at_a_time() {
    std::thread::spawn(|| {
        for _ in 0..30_000 {
            let a = alloc(ObjKind::Array(vec![Value::Nil]));
            let b = alloc(ObjKind::Record(vec![Value::Array(a.clone())]));
            if let ObjKind::Array(xs) = &mut a.borrow_mut().kind {
                xs[0] = Value::Record(b);
            };
        }
        let live = || lumen_pascal::obj::PasHeap::with(|s| s.heap.live_objects());
        assert_eq!(live(), 60_000);
        let parts = (1..).find(|_| lumen_pascal::obj::collect_garbage_for(std::time::Duration::from_millis(2))).unwrap();
        assert!(parts > 1);
        assert_eq!(live(), 0);
    })
    .join()
    .unwrap();
}

#[test]
fn pascal_current_heap_rechecks_a_resized_record_graph() {
    let a = alloc(ObjKind::Array(vec![Value::Nil; 257]));
    let b = alloc(ObjKind::Record(vec![Value::Array(a.clone())]));
    let weak = Gc::downgrade(&b);
    if let ObjKind::Array(xs) = &mut a.borrow_mut().kind {
        xs[256] = Value::Record(b);
    }
    let mut tiny = Workspace::<Obj>::fixed(0).unwrap();
    assert_eq!(tiny.collect_current(), Err(WorkspaceError::Full));
    let mut gc = Workspace::<Obj>::fixed(2 * size_of::<Gc<Obj>>()).unwrap();
    assert!(gc.step_current(1).unwrap().is_none());
    if let ObjKind::Array(xs) = &mut a.borrow_mut().kind {
        xs.swap(0, 256);
        xs.truncate(1);
    }
    (0..65536)
        .find_map(|_| gc.step_current(1).unwrap())
        .expect("pass completes");
    assert!(weak.upgrade().is_some());
    drop(a);
    assert_eq!(gc.collect_current().unwrap().garbage, 2);
    assert!(weak.upgrade().is_none());
}

#[test]
fn a_list_that_holds_itself_is_collected() {
    let mut rt = lumen_pascal::Runtime::new();
    let src = "var a, b: TStringList;\nbegin\n  a := TStringList.Create; b := TStringList.Create;\n  \
        a.AddObject('b', b); b.AddObject('a', a); b.AddObject('b', b);\n  a := nil; b := nil;\nend.\n";
    let program = rt.load("cycle", src).unwrap();
    rt.run_main(&program).unwrap();
    assert_eq!(lumen_pascal::obj::collect_garbage().garbage, 2);
}
