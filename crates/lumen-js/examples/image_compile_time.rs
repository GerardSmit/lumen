//! Time bytecode preparation and native image construction separately.
//! Run with an optimized build. No scripts execute in this benchmark.
use lumen_js::precompiled::{CompiledUnit, PrecompileBundle, SourceKind};
use lumen_js::Precompiled;
use std::hint::black_box;
use std::time::{Duration, Instant};

fn median_ms(times: &mut [Duration]) -> f64 {
    times.sort_unstable();
    times[times.len() / 2].as_secs_f64() * 1000.0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: image_compile_time SCRIPT")?;
    let source = std::fs::read_to_string(path)?;
    let mut parse = Vec::new();
    let mut native = Vec::new();
    let mut total = Vec::new();
    for round in 0..13 {
        let start = Instant::now();
        let unit = CompiledUnit::compile(black_box(&source), SourceKind::Script)?;
        let prepared = start.elapsed();
        let stats = unit.bytecode_stats();
        let mut bundle = PrecompileBundle::new();
        bundle.set_shared_native(true);
        bundle.add_compiled("app.js", unit)?;
        let bytes = bundle.finish();
        let built = start.elapsed();

        // Check the output outside the measured interval. A bytecode-only
        // fallback must never look like an exceptionally fast native build.
        let len = bytes.len();
        let image = Precompiled::from_bytes(bytes.into());
        if image.shared_native_units()? == 0 {
            return Err("no native code generated for this script".into());
        }
        if round == 0 {
            println!(
                "functions={} chunks={} bytes={len}",
                stats.functions, stats.chunks
            );
        }
        if round >= 2 {
            parse.push(prepared);
            native.push(built - prepared);
            total.push(built);
        }
    }
    println!(
        "bytecode_ms={:.3} native_ms={:.3} total_ms={:.3}",
        median_ms(&mut parse),
        median_ms(&mut native),
        median_ms(&mut total),
    );
    Ok(())
}
