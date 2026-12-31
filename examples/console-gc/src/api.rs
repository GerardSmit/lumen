//! An example typed C binding to the same Entity graph as the Rust probe.
//! See console_gc.h for pointer ownership and the single-thread contract.
//! All pointers are opaque. The host never depends on Rust struct offsets.
use super::{Entity, Gc, GcBox, Heap, Workspace};
use alloc::boxed::Box;
use lumen_vm::heap::inline;
use core::{mem::ManuallyDrop, ptr};

#[path = "record.rs"]
mod record;

struct Scene {
    heap: Heap<Entity>,
    workspace: Workspace<Entity>,
    limit: usize,
    slab_bytes: usize,
    storage_bytes: u16,
}

type Actor = *const GcBox<Entity>;

#[no_mangle]
extern "C" fn lumen_scene_open(max_actors: usize, max_chunks: usize) -> *mut Scene {
    open_or_null(max_actors, max_chunks, 0)
}

#[no_mangle]
extern "C" fn lumen_scene_open_fields(
    max_actors: usize,
    max_chunks: usize,
    fields: usize,
) -> *mut Scene {
    if !(1..=64).contains(&fields) {
        return ptr::null_mut();
    }
    open_or_null(max_actors, max_chunks, fields * core::mem::size_of::<f64>())
}

#[no_mangle]
extern "C" fn lumen_scene_open_bytes(max_actors: usize, max_chunks: usize, bytes: usize) -> *mut Scene {
    if !(1..=512).contains(&bytes) {
        return ptr::null_mut();
    }
    open_or_null(max_actors, max_chunks, bytes)
}

fn open_or_null(max_actors: usize, max_chunks: usize, storage_bytes: usize) -> *mut Scene {
    open(max_actors, max_chunks, storage_bytes).map_or_else(|| {
        super::give_back();
        ptr::null_mut()
    }, Box::into_raw)
}

fn open(max_actors: usize, max_chunks: usize, storage_bytes: usize) -> Option<Box<Scene>> {
    inline::class::<Entity>(storage_bytes)?;
    let (workspace, slab_bytes) = inline::fixed_limits::<Entity>(max_actors, max_chunks)?;
    // SAFETY: this boxed scene never moves after the first allocation.
    let heap = unsafe { Heap::for_embedding() }.ok()?;
    super::try_box(Scene {
        heap,
        workspace,
        limit: max_actors,
        slab_bytes,
        storage_bytes: storage_bytes as u16,
    })
}

#[no_mangle]
unsafe extern "C" fn lumen_scene_count(scene: *const Scene) -> usize {
    (*scene).heap.live_objects() as usize
}

#[no_mangle]
unsafe extern "C" fn lumen_scene_step(scene: *mut Scene, work: usize) -> i32 {
    // Borrow only the workspace mutably. Existing boxes refer back to the heap.
    match (*scene).workspace.step(&(*scene).heap, work) {
        Ok(Some(_)) => 1,
        Ok(None) => 0,
        Err(_) => -1,
    }
}

#[no_mangle]
unsafe extern "C" fn lumen_scene_collect(scene: *mut Scene) -> i32 {
    if (*scene).workspace.collect(&(*scene).heap).is_ok() {
        1
    } else {
        -1
    }
}

#[no_mangle]
unsafe extern "C" fn lumen_scene_close(scene: *mut Scene) -> i32 {
    // Refuse to detach a graph that the host still owns. This also keeps
    // the scene usable if the host forgot to release a native root.
    if lumen_scene_collect(scene) != 1 || lumen_scene_count(scene) != 0 {
        return 0;
    }
    drop(Box::from_raw(scene));
    super::give_back();
    1
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_new(scene: *mut Scene, position: u32) -> Actor {
    let s = &*scene;
    if s.heap.live_objects() as usize >= s.limit {
        return ptr::null();
    }
    let entity = Entity {
        position,
        ..Entity::default()
    };
    match s.heap.try_alloc_inline(entity, s.storage_bytes as usize, s.slab_bytes) {
        Ok(actor) => Gc::into_raw(actor),
        Err(_) => ptr::null(),
    }
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_fields(
    scene: *const Scene,
    actor: Actor,
    expected: usize,
) -> *mut f64 {
    let Some(bytes) = expected.checked_mul(core::mem::size_of::<f64>()) else {
        return ptr::null_mut();
    };
    lumen_actor_storage(scene, actor, bytes).cast()
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_storage(
    scene: *const Scene,
    actor: Actor,
    expected: usize,
) -> *mut u8 {
    let s = &*scene;
    if expected == 0 || expected != s.storage_bytes as usize || actor.is_null() {
        return ptr::null_mut();
    }
    let handle = ManuallyDrop::new(Gc::from_raw(actor));
    if !s.heap.owns(&handle) {
        return ptr::null_mut();
    }
    inline::storage(actor)
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_retain(actor: Actor) {
    if !actor.is_null() {
        Gc::increment_strong_count(actor);
    }
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_release(actor: Actor) {
    if !actor.is_null() {
        Gc::decrement_strong_count(actor);
    }
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_position(actor: Actor) -> u32 {
    (*actor).borrow().position
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_set_position(actor: Actor, position: u32) {
    (*actor).borrow_mut().position = position;
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_next(actor: Actor) -> Actor {
    (*actor)
        .borrow()
        .next
        .clone()
        .map_or(ptr::null(), Gc::into_raw)
}

#[no_mangle]
unsafe extern "C" fn lumen_actor_link(scene: *const Scene, actor: Actor, next: Actor) -> i32 {
    let heap = &(*scene).heap;
    // The host keeps both counts. Only the handle cloned below is transferred.
    let from = ManuallyDrop::new(Gc::from_raw(actor));
    if !heap.owns(&from) {
        return 0;
    }
    let edge = if next.is_null() {
        None
    } else {
        let target = ManuallyDrop::new(Gc::from_raw(next));
        if !heap.owns(&target) {
            return 0;
        }
        Some(Gc::clone(&target))
    };
    // Retain first. Releasing the old target can cascade through other boxes.
    from.borrow_mut().next = edge;
    1
}

#[test]
fn retiring_dispatch_entry_keeps_the_active_frame_alive() {
    // Model a compatible reload. The old invocation owns a capture independently
    // of the dispatch slot. No new code or heap is needed to test that lifetime.
    unsafe {
        let scene = lumen_scene_open(3, 1);
        assert!(!scene.is_null());
        let mut dispatch = lumen_actor_new(scene, 41);
        let state = lumen_actor_new(scene, 10);
        assert!(!dispatch.is_null() && !state.is_null());
        assert_eq!(lumen_actor_link(scene, dispatch, state), 1);
        assert_eq!(lumen_actor_link(scene, state, state), 1);
        lumen_actor_release(state);

        let frame = dispatch;
        lumen_actor_retain(frame);
        assert_eq!(lumen_scene_step(scene, 1), 0);
        let replacement = lumen_actor_new(scene, 42);
        assert!(!replacement.is_null());
        let carry = lumen_actor_next(frame);
        assert_eq!(lumen_actor_link(scene, replacement, carry), 1);
        lumen_actor_release(carry);
        lumen_actor_release(core::mem::replace(&mut dispatch, replacement));

        // A poll that started before the replacement must see both callers.
        assert!((0..32).any(|_| lumen_scene_step(scene, 2) == 1));
        assert_eq!(lumen_scene_count(scene), 3);
        assert_eq!(lumen_actor_position(frame), 41);
        let shared = lumen_actor_next(frame);
        lumen_actor_set_position(shared, 11);
        lumen_actor_release(shared);
        lumen_actor_release(frame);

        assert_eq!(lumen_scene_collect(scene), 1);
        assert_eq!(lumen_scene_count(scene), 2);
        assert_eq!(lumen_actor_position(dispatch), 42);
        let shared = lumen_actor_next(dispatch);
        assert_eq!(lumen_actor_position(shared), 11);
        lumen_actor_release(shared);
        lumen_actor_release(dispatch);
        assert_eq!(lumen_scene_close(scene), 1);
    }
}

#[test]
fn owned_roots_and_cross_scene_edges() {
    // SAFETY: the test follows the C contract, including releasing each
    // count even when a store or an early close fails.
    unsafe {
        assert!(lumen_scene_open(usize::MAX, 1).is_null());
        assert!(lumen_scene_open(1, 0).is_null());
        let a = lumen_scene_open(2, 1);
        let b = lumen_scene_open(1, 1);
        assert!(!a.is_null() && !b.is_null());
        let x = lumen_actor_new(a, 20);
        let y = lumen_actor_new(a, 21);
        let z = lumen_actor_new(b, 22);
        assert!(!x.is_null() && !y.is_null() && !z.is_null());
        assert!(lumen_actor_new(a, 23).is_null());
        assert_eq!(lumen_actor_link(a, x, y), 1);
        assert_eq!(lumen_actor_link(a, y, x), 1);
        assert_eq!(lumen_actor_link(a, x, z), 0);
        assert_eq!(lumen_actor_link(b, x, z), 0);
        lumen_actor_release(y);
        assert_eq!(lumen_scene_step(a, 1), 0);
        let root = lumen_actor_next(x);
        assert_eq!(root, y);
        lumen_actor_release(x);
        assert_eq!(lumen_scene_close(a), 0);
        assert_eq!(lumen_scene_count(a), 2);
        assert_eq!(lumen_actor_position(root), 21);
        lumen_actor_release(root);
        assert_eq!(lumen_scene_close(a), 1);
        lumen_actor_release(z);
        assert_eq!(lumen_scene_close(b), 1);
    }
}
