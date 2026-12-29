//! The compact collector at real language boundaries, including native roots,
//! packed arrays, changes of weak mode and the precompiled image loader.
use lumen_luau::obj::{live_objects, new_table, slab_bytes, table, table_mut, Obj};
use lumen_luau::table::Table;
use lumen_luau::{Runtime, Value};
use lumen_vm::heap::{Gc, CHUNK_BYTES};

fn self_cycle() -> Value {
    let v = new_table(Table::new());
    table_mut(v.as_table().unwrap()).set_str("self", v.clone());
    v
}

#[test]
fn weak_mode_is_read_again_when_the_estimate_is_verified() {
    let mut rt = Runtime::bare();
    let meta = new_table(Table::new());
    let m = meta.as_table().unwrap();
    table_mut(m).set_str("__mode", Value::str("v"));
    let holder = new_table(Table::new());
    let h = holder.as_table().unwrap();
    table_mut(h).meta = Some(m.clone());
    table_mut(h).set_int(1, self_cycle());
    // Change a weak edge to strong after the speculative scan saw it.
    while !h.gc_in_set() {
        assert!(rt.step_gc(1).unwrap().is_none());
    }
    table_mut(m).set_str("__mode", Value::str(""));
    let first = rt.step_gc(usize::MAX).unwrap().unwrap();
    assert_eq!(first.garbage, 0);
    assert!(matches!(table(h).get_int(1), Value::Table(_)));
    table_mut(m).set_str("__mode", Value::str("v"));
    let second = rt.step_gc(usize::MAX).unwrap().unwrap();
    assert_eq!(second.garbage, 1);
    assert!(table(h).get_int(1).is_nil());
}

#[test]
fn fixed_workspace_exhaustion_is_recoverable() {
    let mut rt = Runtime::bare();
    let initial = live_objects();
    let live = self_cycle();
    let h = live.as_table().unwrap();
    drop(self_cycle());
    let bytes = std::mem::size_of::<Gc<Obj>>();
    rt.set_gc_workspace_limit(bytes).unwrap();
    assert_eq!(rt.gc_workspace_bytes(), bytes);
    let error = rt.collect_gc().unwrap_err();
    assert_eq!(error.message(), "not enough memory");
    assert_eq!(live_objects(), initial + 2);
    assert!(!h.gc_in_set() && !h.gc_marked());
    assert_eq!(Gc::strong_count(h), 2);
    assert!(Gc::ptr_eq(h, table(h).get_str(b"self").as_table().unwrap()));
    // A stepped pass needs space only for the one unreachable cycle.
    assert_eq!(rt.step_gc(usize::MAX).unwrap().unwrap().garbage, 1);
    assert_eq!(rt.gc_workspace_bytes(), bytes);
    drop(live);
    rt.set_gc_workspace_limit(0).unwrap();
    assert_eq!(rt.collect_gc().unwrap().garbage, 1);
    assert_eq!(live_objects(), initial);
}

#[test]
fn script_controls_advance_real_work_while_automatic_collection_is_stopped() {
    let mut rt = Runtime::new();
    let f = rt
        .load(
            br#"
        collectgarbage("stop")
        local oldgoal = collectgarbage("setgoal", 160)
        local oldmul = collectgarbage("setstepmul", 100)
        local oldsize = collectgarbage("setstepsize", 8)
        assert(collectgarbage("setgoal", oldgoal) == 160)
        assert(collectgarbage("setstepmul", oldmul) == 100)
        assert(collectgarbage("setstepsize", oldsize) == 8)
        local weak = setmetatable({}, {__mode = "v"})
        local keep = {}
        for i = 1, 200 do
            local x = { i }
            x.self = x
            weak[i] = x
            if i % 2 == 0 then keep[i] = x end
        end
        assert(not collectgarbage("step", 1))
        assert(not collectgarbage("isrunning"))
        assert(collectgarbage("step", math.huge))
        for i = 1, 200 do
            assert(weak[i] == keep[i])
        end
        collectgarbage("restart")
        return keep[2][1]
    "#,
            "=step",
        )
        .unwrap();
    let result = rt.run_main(f, &[]).unwrap();
    assert!(matches!(result[0], Value::Num(2.0)));
    rt.collect_gc().unwrap();
}

#[test]
fn precompiled_scene_keeps_closures_and_parked_coroutines_alive() {
    let mut rt = Runtime::new();
    let image = rt
        .compile_image(
            br#"
        local weak = setmetatable({}, {__mode = "v"})
        local co = coroutine.create(function()
            local state = { frame = 17 }
            local function nextframe()
                state.frame += 1
                return state.frame
            end
            weak[1] = state
            coroutine.yield()
            return nextframe()
        end)
        assert(coroutine.resume(co))
        for i = 1, 300 do
            local t = {}
            t.self = t
            weak[i+1] = t
        end
        collectgarbage("collect")
        assert(weak[1].frame == 17 and weak[2] == nil)
        local ok, n = coroutine.resume(co)
        assert(ok)
        return n
    "#,
            "=scene",
        )
        .unwrap();
    rt.set_gc_workspace_limit(64 << 10).unwrap();
    let mut baseline = None;
    for _ in 0..5 {
        let (f, _) = rt.load_image(&image).unwrap();
        let result = rt.run_main(f, &[]).unwrap();
        assert!(matches!(result[0], Value::Num(18.0)));
        rt.collect_gc().unwrap();
        let count = live_objects();
        assert_eq!(*baseline.get_or_insert(count), count);
        assert_eq!(rt.gc_workspace_bytes(), 64 << 10);
    }
}

#[test]
fn script_table_growth_respects_the_slab_ceiling_and_recovers() {
    let mut rt = Runtime::new();
    let f = rt
        .load(
            br#"
        collectgarbage("stop")
        local held = {}
        for i = 1, 100000 do held[i] = {} end
    "#,
            "=pressure",
        )
        .unwrap();
    let initial = slab_bytes();
    rt.set_heap_limit(CHUNK_BYTES);
    let error = rt.run_main(f, &[]).unwrap_err();
    assert_eq!(error.message(), "not enough memory");
    assert!(slab_bytes() <= initial + CHUNK_BYTES);
    rt.set_heap_limit(0);
    rt.collect_gc().unwrap();
    let f = rt
        .load(b"return table.create(50, 42)[50]", "=again")
        .unwrap();
    assert!(matches!(rt.run_main(f, &[]).unwrap()[0], Value::Num(42.0)));
}

#[test]
fn scene_unload_releases_cache_but_preserves_fixed_reservations() {
    let mut rt = Runtime::new();
    for _ in 0..1024 {
        drop(self_cycle());
    }
    assert!(rt.collect_gc().unwrap().garbage >= 1024);
    let cached = rt.gc_workspace_bytes();
    assert!(cached >= 1024 * std::mem::size_of::<Gc<Obj>>());
    assert!(rt.release_gc_memory() >= cached);
    assert_eq!(rt.gc_workspace_bytes(), 0);
    rt.set_gc_workspace_limit(16 << 10).unwrap();
    rt.release_gc_memory();
    assert_eq!(rt.gc_workspace_bytes(), 16 << 10);
    drop(self_cycle());
    assert_eq!(rt.collect_gc().unwrap().garbage, 1);
}

#[test]
fn automatic_workspace_exhaustion_surfaces_at_a_safe_point() {
    let mut rt = Runtime::new();
    rt.set_gc_workspace_limit(std::mem::size_of::<Gc<Obj>>())
        .unwrap();
    rt.set_gc_step_size(1024);
    rt.set_heap_limit(2 * CHUNK_BYTES);
    let f = rt
        .load(
            br#"
        for i = 1, 2000 do
            local cycle = {}
            cycle.self = cycle
        end
    "#,
            "=automatic",
        )
        .unwrap();
    let error = rt.run_main(f, &[]).unwrap_err();
    assert_eq!(error.message(), "not enough memory");
    rt.set_heap_limit(0);
    rt.set_gc_workspace_limit(0).unwrap();
    assert!(rt.collect_gc().unwrap().garbage > 0);
    let f = rt.load(b"return 40 + 2", "=resume").unwrap();
    assert!(matches!(rt.run_main(f, &[]).unwrap()[0], Value::Num(42.0)));
}

#[test]
fn single_packed_array_allocation_is_checked_even_without_allocator_counters() {
    let mut rt = Runtime::new();
    let f = rt.load(b"return table.create(65536, 1)", "=large").unwrap();
    rt.set_heap_limit(16 << 10);
    let error = rt.run_main(f, &[]).unwrap_err();
    assert_eq!(error.message(), "not enough memory");
}

#[test]
fn a_cycle_through_a_native_that_a_coroutine_yielded_in_is_collected() {
    let cases = [
        "table.sort(t, function() coroutine.yield() return false end)",
        "table.foreach(t, function() coroutine.yield() end)",
        "('x'):gsub('x', function() coroutine.yield() return t.co and 'y' end)",
        "load(function() coroutine.yield() end, 'x', 't', t)",
        "print(1, setmetatable(t, {__tostring = function() coroutine.yield() return 'x' end}))",
        "local s = t .. t .. t",
    ];
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(move || {
            for case in cases {
                let mut rt = Runtime::new();
                rt.open_lua();
                let mut run = |src: &str| {
                    let f = rt.load(src.as_bytes(), "=test").unwrap_or_else(|e| panic!("{}", e.message()));
                    rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{case}: {}", e.message()));
                    rt.collect_gc().unwrap();
                    live_objects()
                };
                let src = |keep: &str| format!(
                    "for i = 1, 100 do
                         local t = setmetatable({{3, 2, 1}}, {{__concat = function() coroutine.yield() return 'x' end}})
                         t.co = coroutine.create(function() {case} end)
                         assert(coroutine.resume(t.co))
                         assert(coroutine.status(t.co) == 'suspended')
                         {keep}
                     end"
                );
                run(&src(""));
                let before = run(&src(""));
                let after = run(&src(""));
                assert!(after <= before + 5, "{case}: {before} objects, then {after}");
                run("kept = {}");
                assert!(run(&src("kept[i] = t")) > before + 100, "{case}");
                run("for _, t in ipairs(kept) do assert(coroutine.resume(rawget(t, 'co'))) end");
            }
        })
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}
