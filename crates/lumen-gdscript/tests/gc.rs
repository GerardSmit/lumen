use lumen_gdscript::class::{ClassObj, MethodInfo};
use lumen_gdscript::obj::{alloc, collect_garbage, ArrayObj, NativeFn, Obj, ObjKind};
use lumen_gdscript::types::TypeSpec;
use lumen_gdscript::Value;
use lumen_vm::collect::compact::Workspace;
use lumen_vm::heap::Gc;
use std::rc::Rc;

#[test]
fn gdscript_inherited_method_stays_live_through_a_shared_descriptor() {
    for compact in [false, true] {
        let fun = alloc(ObjKind::Native(NativeFn {
            name: "test".into(),
            f: |_, _| Ok(Value::Nil),
            upvals: vec![Value::Int(7)],
            arity: None,
            raw: None,
            leaf: false,
        }));
        let weak = Gc::downgrade(&fun);
        let method = Rc::new(MethodInfo {
            name: "test".into(),
            func: Value::Func(fun),
            is_static: false,
            params: Vec::new(),
            param_names: Vec::new(),
            required: 0,
            rest: false,
            ret: TypeSpec::Void,
            is_coroutine: false,
            is_abstract: false,
            script: true,
        });
        let mut outer = ClassObj::native("Outer", None);
        let mut inner = ClassObj::native("Inner", None);
        outer.methods.insert(method.name.clone(), method.clone());
        inner.methods.insert(method.name.clone(), method.clone());
        let outer = alloc(ObjKind::Class(outer));
        inner.outer = Some(outer.clone());
        let inner = alloc(ObjKind::Class(inner));
        if let ObjKind::Class(c) = &mut outer.borrow_mut().kind {
            c.inner.push(inner);
        }
        drop(outer);
        let stats = if compact {
            Workspace::<Obj>::default().collect_current().unwrap()
        } else {
            collect_garbage()
        };
        assert_eq!((stats.marked, stats.garbage), (1, 2));
        let g = weak.upgrade().unwrap();
        let ObjKind::Native(n) = &g.borrow().kind else {
            panic!()
        };
        assert!(matches!(n.upvals.as_slice(), [Value::Int(7)]));
        drop(method);
    }
}

#[test]
fn gdscript_cycles_go_a_part_at_a_time() {
    std::thread::spawn(|| {
        let array = |items| alloc(ObjKind::Array(ArrayObj { items, elem: None, read_only: false }));
        let kept = array(vec![Value::Int(1)]);
        for _ in 0..30_000 {
            let a = array(Vec::new());
            let b = array(vec![Value::Array(a.clone()), Value::Array(kept.clone())]);
            if let ObjKind::Array(xs) = &mut a.borrow_mut().kind {
                xs.items.push(Value::Array(b));
            };
        }
        let live = || lumen_gdscript::obj::GdHeap::with(|s| s.heap.live_objects());
        assert_eq!(live(), 60_001);
        let parts = (1..).find(|_| lumen_gdscript::obj::collect_garbage_for(std::time::Duration::from_millis(2))).unwrap();
        assert!(parts > 1);
        assert_eq!(live(), 1);
        assert_eq!(Gc::strong_count(&kept), 1);
    })
    .join()
    .unwrap();
}

#[test]
fn gdscript_array_survives_sliced_tracing_and_reclaims_a_cycle() {
    let a = alloc(ObjKind::Array(ArrayObj {
        items: vec![Value::Nil; 193],
        elem: None,
        read_only: false,
    }));
    if let ObjKind::Array(xs) = &mut a.borrow_mut().kind {
        xs.items[192] = Value::Array(a.clone());
    }
    let mut gc = Workspace::<Obj>::fixed(size_of::<Gc<Obj>>()).unwrap();
    assert!(gc.step_current(1).unwrap().is_none());
    let weak = Gc::downgrade(&a);
    drop(a);
    let pass = (0..65536)
        .find_map(|_| gc.step_current(1).unwrap())
        .expect("pass completes");
    assert_eq!(pass.garbage, 1);
    assert!(weak.upgrade().is_none());
}
