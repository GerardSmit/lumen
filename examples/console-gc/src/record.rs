//! Exercise plain field accesses on a GC object. The exported function
//! receives only the data array, never a pointer to a header or a GC edge.
use super::*;

type Update = unsafe extern "C" fn(*mut f64) -> f64;

#[no_mangle]
unsafe extern "C" fn lumen_run_record(update: Option<Update>) -> u32 {
    let Some(update) = update else { return 1 };
    let scene = lumen_scene_open_fields(2, 1, 2);
    if scene.is_null() {
        return 2;
    }
    let mut active = lumen_actor_new(scene, 0);
    let other = lumen_actor_new(scene, 1);
    let first = lumen_actor_fields(scene, active, 2);
    let second = lumen_actor_fields(scene, other, 2);
    if first.is_null() || second.is_null() {
        lumen_actor_release(active);
        lumen_actor_release(other);
        lumen_scene_close(scene);
        return 3;
    }
    first.write(0.5);
    first.add(1).write(2.0);
    second.write(-1.25);
    second.add(1).write(50.0);
    let linked =
        lumen_actor_link(scene, active, other) == 1 && lumen_actor_link(scene, other, active) == 1;
    lumen_actor_release(other);
    let mut result = if linked { 0 } else { 4 };
    // Keep an independent expected position per actor. Reversed field
    // order catches accidental use of the original language's offsets.
    for frame in 0..64 {
        if result != 0 {
            break;
        }
        let (speed, start) = if frame % 2 == 0 {
            (0.5, 2.0)
        } else {
            (-1.25, 50.0)
        };
        let expected = start + speed * ((frame / 2 + 1) as f64);
        let fields = lumen_actor_fields(scene, active, 2);
        // SAFETY: active is a counted root and the caller promises a
        // leaf update with exactly two doubles and no pointer escape.
        if fields.is_null()
            || update(fields) != expected
            || *fields != speed
            || *fields.add(1) != expected
        {
            result = 5;
            break;
        }
        let next = lumen_actor_next(active);
        if next.is_null() {
            result = 6;
            break;
        }
        lumen_actor_release(active);
        active = next;
        if lumen_scene_step(scene, 1) < 0 || lumen_scene_count(scene) != 2 {
            result = 7;
            break;
        }
    }
    lumen_actor_release(active);
    if lumen_scene_close(scene) != 1 {
        return 8;
    }
    result
}

#[test]
fn numeric_storage_uses_exact_bytes_and_requires_a_live_actor() {
    // SAFETY: all accesses use the matching scene and an owned actor.
    unsafe {
        for size in [0, 513, usize::MAX] {
            assert!(lumen_scene_open_bytes(1, 1, size).is_null());
        }
        for size in [1, 12, 28, 32, 63, 512] {
            let scene = lumen_scene_open_bytes(1, 1, size);
            assert!(!scene.is_null());
            let actor = lumen_actor_new(scene, 42);
            assert!(!actor.is_null());
            assert!(lumen_actor_storage(scene, actor, size + 1).is_null());
            assert!(lumen_actor_fields(scene, actor, usize::MAX).is_null());
            let raw = lumen_actor_storage(scene, actor, size);
            assert!(!raw.is_null());
            assert_eq!(raw.addr() % 8, 0);
            raw.write_bytes(0xab, size);
            assert_eq!(lumen_scene_collect(scene), 1);
            let raw = lumen_actor_storage(scene, actor, size);
            assert_eq!(*raw.add(size - 1), 0xab);
            lumen_actor_release(actor);
            let actor = lumen_actor_new(scene, 24);
            let raw = lumen_actor_storage(scene, actor, size);
            assert!(!raw.is_null());
            assert!(core::slice::from_raw_parts(raw, size).iter().all(|&b| b == 0));
            lumen_actor_release(actor);
            assert_eq!(lumen_scene_close(scene), 1);
        }
    }
}

#[test]
fn actor_fields_are_bounded_aligned_and_cleared_on_reuse() {
    // SAFETY: only the exact live owner and field count can yield a
    // pointer. No field pointer is accessed after releasing its actor.
    unsafe {
        assert!(lumen_scene_open_fields(1, 1, 0).is_null());
        assert!(lumen_scene_open_fields(1, 1, 65).is_null());
        assert!(lumen_scene_open_fields(1, 1, usize::MAX).is_null());
        let bare = lumen_scene_open(1, 1);
        let old = lumen_actor_new(bare, 42);
        assert!(lumen_actor_fields(bare, old, 0).is_null());
        for width in [1, 2, 3, 5, 10, 17, 33, 64] {
            let scene = lumen_scene_open_fields(3, 1, width);
            assert!(!scene.is_null());
            assert!(lumen_actor_fields(scene, old, width).is_null());
            let a = lumen_actor_new(scene, 42);
            let b = lumen_actor_new(scene, 7);
            assert!(lumen_actor_fields(scene, a, width + 1).is_null());
            assert!(lumen_actor_fields(scene, b, width - 1).is_null());
            let x = lumen_actor_fields(scene, a, width);
            let y = lumen_actor_fields(scene, b, width);
            assert!(!x.is_null() && !y.is_null());
            assert_eq!(x.addr() % 8, 0);
            assert_eq!(y.addr() % 8, 0);
            for k in 0..width {
                assert_eq!((*x.add(k)).to_bits(), 0);
                x.add(k).write(100.0 + k as f64);
            }
            assert_eq!(lumen_actor_link(scene, a, b), 1);
            assert_eq!(lumen_scene_collect(scene), 1);
            for k in 0..width {
                assert_eq!(*x.add(k), 100.0 + k as f64);
                assert_eq!((*y.add(k)).to_bits(), 0);
            }
            lumen_actor_release(a);
            let fresh = lumen_actor_new(scene, 1);
            let fields = lumen_actor_fields(scene, fresh, width);
            assert!(!fields.is_null());
            for k in 0..width {
                assert_eq!((*fields.add(k)).to_bits(), 0);
            }
            assert_eq!(lumen_actor_position(b), 7);
            lumen_actor_release(fresh);
            lumen_actor_release(b);
            assert_eq!(lumen_scene_close(scene), 1);
        }
        lumen_actor_release(old);
        assert_eq!(lumen_scene_close(bare), 1);
    }
}

#[test]
fn record_updates_must_change_the_correct_field_and_return_it() {
    unsafe extern "C" fn step(p: *mut f64) -> f64 {
        *p.add(1) += *p;
        *p.add(1)
    }
    unsafe extern "C" fn no_store(p: *mut f64) -> f64 {
        *p.add(1) + *p
    }
    unsafe extern "C" fn wrong_field(p: *mut f64) -> f64 {
        *p += *p.add(1);
        *p
    }
    // SAFETY: the callbacks only access the two provided doubles.
    unsafe {
        assert_eq!(lumen_run_record(None), 1);
        assert_eq!(lumen_run_record(Some(no_store)), 5);
        assert_eq!(lumen_run_record(Some(wrong_field)), 5);
        assert_eq!(lumen_run_record(Some(step)), 0);
    }
}
