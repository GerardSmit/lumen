//! Time what a precompiled image costs: parsing and encoding the script, then writing the image.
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
    let (mut parse, mut write, mut total) = (Vec::new(), Vec::new(), Vec::new());
    for round in 0..13 {
        let start = Instant::now();
        let unit = CompiledUnit::compile(black_box(&source), SourceKind::Script)?;
        let prepared = start.elapsed();
        let mut bundle = PrecompileBundle::new();
        bundle.add_compiled("app.js", unit)?;
        let bytes = bundle.finish();
        let built = start.elapsed();

        // Check the image outside the measured interval.
        let len = bytes.len();
        Precompiled::from_bytes(bytes.into()).validate()?;
        if round == 0 {
            println!("bytes={len}");
        }
        if round >= 2 {
            parse.push(prepared);
            write.push(built - prepared);
            total.push(built);
        }
    }
    println!(
        "parse_ms={:.3} write_ms={:.3} total_ms={:.3}",
        median_ms(&mut parse),
        median_ms(&mut write),
        median_ms(&mut total),
    );
    Ok(())
}
