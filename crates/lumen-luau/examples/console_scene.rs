//! Host-side measurement of a Luau scene on the bytecode interpreter.
//! See docs/console-gc.md for commands and the limits of these measurements.
use lumen_luau::obj::{live_objects, slab_bytes, Obj};
use lumen_luau::{Runtime, Value};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::JitMode;
use lumen_vm::heap::{GcBox, CHUNK_BYTES, PROFILE};
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
#[global_allocator]
static ALLOC: lumen_common::fastalloc::ClassAlloc = lumen_common::fastalloc::ClassAlloc;

const FRAMES: usize = 1800;
const BUDGET: usize = 512 << 10;
const WORKSPACE: usize = 16 << 10;
const WORK: usize = 128;

const SCENE: &[u8] = br#"
    collectgarbage("stop")
    local actors = table.create(96)
    for i = 1, 96 do actors[i] = { i, 0 } end
    local weak = setmetatable({}, { __mode = "v" })
    local function move(x: number, speed: number): number
        return x + speed
    end
    return function(frame: number)
        local sum = 0
        for i = 1, 96 do
            local actor = actors[i]
            actor[2] = move(actor[2], actor[1])
            sum += actor[2]
        end
        for i = 1, 8 do
            local event = { frame, i }
            event.self = event
            weak[i] = event
        end
        return sum
    end
"#;

fn report(label: &str, times: &mut [Duration]) {
    times.sort_unstable();
    let us = |pct: usize| times[(times.len() - 1) * pct / 100].as_secs_f64() * 1e6;
    println!(
        "{label} n={} p50={:.2}us p99={:.2}us max={:.2}us",
        times.len(),
        us(50),
        us(99),
        us(100)
    );
}

fn main() {
    #[cfg(feature = "jit")]
    JitMode::set_process_default(Some(JitMode::Off));
    let mut rt = Runtime::new();
    let image = rt.compile_image(SCENE, "=scene").unwrap();
    let (main, _) = rt.load_image(&image).unwrap();
    let tick = rt.run_main(main, &[]).unwrap().remove(0);
    let mut slices = Vec::with_capacity(FRAMES);
    let mut finishes = Vec::with_capacity(FRAMES);
    let mut frames = Vec::with_capacity(FRAMES);
    rt.call(&tick, &[Value::Num(0.0)]).unwrap();
    rt.collect_gc().unwrap();
    let initial = live_objects();
    // Exclude compilation, initialization and the host's timers. Include the
    // fixed workspace and count slab growth from this point forward.
    rt.set_heap_limit(BUDGET);
    rt.set_gc_workspace_limit(WORKSPACE).unwrap();
    let mut peak = 0;
    let mut slabs = 0;
    let mut reclaimed = 0;
    for frame in 1..=FRAMES {
        let start = Instant::now();
        let result = rt.call(&tick, &[Value::Num(frame as f64)]).unwrap();
        let expected = ((frame + 1) * 96 * 97 / 2) as f64;
        assert!(matches!(result[0], Value::Num(x) if x == expected));
        peak = peak.max(rt.heap_used());
        slabs = slabs.max(slab_bytes());
        let before = Instant::now();
        let stats = rt.step_gc(WORK).unwrap();
        let elapsed = before.elapsed();
        if let Some(stats) = stats {
            finishes.push(elapsed);
            reclaimed += stats.garbage;
        } else {
            slices.push(elapsed);
        }
        frames.push(start.elapsed());
    }
    reclaimed += rt.collect_gc().unwrap().garbage;
    assert_eq!(live_objects(), initial);
    assert_eq!(reclaimed, FRAMES * 8);
    assert!(peak <= BUDGET);
    assert_eq!(rt.gc_workspace_bytes(), WORKSPACE);
    println!(
        "{PROFILE:?} chunk={CHUNK_BYTES} box={} image={}",
        size_of::<GcBox<Obj>>(),
        image.len()
    );
    println!("live={initial} cycles={reclaimed} peak_slab={slabs} sampled_growth={peak} workspace={WORKSPACE}");
    report("probe", &mut slices);
    report("finish", &mut finishes);
    report("frame", &mut frames);
}
