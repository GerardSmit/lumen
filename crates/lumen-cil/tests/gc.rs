use lumen_cil::heap::{alloc_sz_array, ref_word, retain_word, Obj};
use lumen_cil::types::method_table::{flags, MethodTable, Shape};
use lumen_cil::value::Value;
use lumen_vm::collect::compact::Workspace;
use lumen_vm::heap::Gc;

#[test]
fn cil_reference_map_survives_polling_an_external_array_body() {
    let mut mt = MethodTable::new(
        0,
        flags::HAS_COMPONENT_SIZE | flags::CONTAINS_GC_POINTERS | 8,
        24,
    );
    mt.shape = Shape::SzArray;
    mt.data_off = 16;
    mt.set_refs(vec![0]);
    let array = alloc_sz_array(&mt, 257);
    let word = ref_word(&Value::Obj(array.clone()));
    let weak = Gc::downgrade(&array);
    // SAFETY: this is the last zero-initialized reference slot in a live
    // array. Transfer one count to the slot before storing the self edge.
    unsafe {
        retain_word(word);
        array
            .borrow()
            .body()
            .add(256 * 8)
            .cast::<usize>()
            .write(word);
    }
    let mut gc = Workspace::<Obj>::fixed(size_of::<Gc<Obj>>()).unwrap();
    assert!(gc.step_current(1).unwrap().is_none());
    (0..65536)
        .find_map(|_| gc.step_current(1).unwrap())
        .expect("pass completes");
    assert!(weak.upgrade().is_some());
    drop(array);
    assert_eq!(gc.collect_current().unwrap().garbage, 1);
    assert!(weak.upgrade().is_none());
}
