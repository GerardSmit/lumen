use lumen_pascal::obj::{alloc, Obj, ObjKind};
use lumen_pascal::Value;
use lumen_vm::collect::compact::{Workspace, WorkspaceError};
use lumen_vm::heap::Gc;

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
