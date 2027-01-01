use super::*;
use crate::{bytecode::Tier, Completion, Engine};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

#[derive(Clone)]
struct Source {
    bytes: Rc<[u8]>,
    reads: Rc<RefCell<Vec<Range<usize>>>>,
    unavailable: Rc<Cell<bool>>,
}

impl Source {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: bytes.into(),
            reads: Rc::default(),
            unavailable: Rc::default(),
        }
    }

    fn store(&self) -> Range<usize> {
        let data = lumen_common::aot::Container::parse(&self.bytes)
            .unwrap()
            .sections
            .into_iter()
            .find(|s| s.kind == SEC_STORE)
            .unwrap()
            .data;
        let offset = data.as_ptr() as usize - self.bytes.as_ptr() as usize;
        offset..offset + data.len()
    }
}

impl ReadAt for Source {
    fn extent(&self) -> usize {
        self.bytes.len()
    }

    fn read_exact_at(&self, off: usize, dst: &mut [u8]) -> Result<(), &'static str> {
        if self.unavailable.get() {
            return Err("image no longer available");
        }
        self.bytes.read_exact_at(off, dst)?;
        self.reads.borrow_mut().push(off..off + dst.len());
        Ok(())
    }
}

fn value(engine: &mut Engine, expr: &str) -> String {
    match engine.eval(expr, false) {
        Ok(Completion::Value(value)) => value,
        Ok(Completion::Throw { name, message }) => panic!("{expr}: {name} {message}"),
        Err(e) => panic!("{expr}: {}", e.message),
    }
}

fn opened(source: &Source, budget: usize) -> Streamed {
    Streamed::open(
        source.clone(),
        StreamLimits {
            cache_bytes: budget,
            ..Default::default()
        },
    )
    .unwrap()
}

#[test]
fn the_unused_tail_is_never_read_and_a_cold_body_can_reload() {
    let source = Source::new(
        precompile(
            &format!(
                "function hot(x) {{return x+1}} function cold() {{return '{}'}}",
                "q".repeat(STORE_BLOCK * 7)
            ),
            SourceKind::Script,
        )
        .unwrap(),
    );
    let store = source.store();
    let image = opened(&source, STORE_BLOCK);
    let unit = image.parsed.units[0].data.split_ast().unwrap();
    let functions = unit.all_functions().unwrap();
    assert_eq!(functions.len(), 2);
    assert!(functions.iter().all(|f| f.body_is_aot_deferred()));
    assert!(source
        .reads
        .borrow()
        .iter()
        .all(|r| r.end <= store.start || r.start >= store.end));
    functions[0].ensure_body().unwrap();
    assert_eq!(image.stats().misses, 1);
    assert!(source.reads.borrow().iter().all(|r| r.end != store.end));
    let before = image.stats().reads;
    assert!(functions[0].release_body());
    functions[0].ensure_body().unwrap();
    assert_eq!(image.stats().reads, before);
    assert_eq!(image.stats().hits, 1);
    image.clear_cache();
    assert_eq!(image.stats().cached_bytes, 0);
    assert!(functions[0].release_body());
    functions[0].ensure_body().unwrap();
    assert_eq!(image.stats().reads, before + 1);
    functions[1].ensure_body().unwrap();
    assert!(image.stats().evictions >= 6);
    assert!(image.stats().peak_cached_bytes <= STORE_BLOCK);
}

#[test]
fn live_closures_and_parked_generators_outlast_the_directory_handle() {
    let code = "function make(x) { return () => ++x; }\nfunction* walk() { yield make(1)(); yield late(8); }\nfunction late(x) { return x * 2; }\nfunction trace() { return new Error('test').stack; }";
    for tier in [Tier::Interp, Tier::Bytecode] {
        let unit = CompiledUnit::compile_with_options(
            code,
            SourceKind::Script,
            CompileOptions {
                bytecode: true,
                keep_source: true,
            },
        )
        .unwrap();
        let mut bundle = PrecompileBundle::new();
        bundle.add_compiled("actor.js", unit).unwrap();
        let source = Source::new(bundle.finish());
        let image = opened(&source, 0);
        let mut engine = Engine::new();
        engine.set_tier(tier);
        assert!(matches!(
            engine.load_streamed(&image),
            Ok(Completion::Value(_))
        ));
        assert_eq!(
            value(&mut engine, "var f=make(5), g=walk(); g.next().value"),
            "2"
        );
        assert_eq!(image.stats().peak_cached_bytes, 0);
        image.clear_cache();
        drop(image);
        drop(source);
        assert_eq!(value(&mut engine, "f() + f()"), "13");
        assert_eq!(value(&mut engine, "g.next().value"), "16");
        assert_eq!(
            value(&mut engine, "late.toString()"),
            "function late(x) { return x * 2; }"
        );
        assert_eq!(
            value(&mut engine, "trace().includes('actor.js:4:27')"),
            "true"
        );
    }
}

#[test]
fn image_identity_and_read_failures_are_local_to_a_single_open() {
    let input = |x| {
        Source::new(
            precompile(
                &format!("function read() {{return {x}}}"),
                SourceKind::Script,
            )
            .unwrap(),
        )
    };
    let first = input(13);
    let second = input(21);
    let open = |source: &Source| {
        let image = opened(source, STORE_BLOCK);
        let mut engine = Engine::new();
        engine.set_tier(Tier::Interp);
        assert!(matches!(
            engine.load_streamed(&image),
            Ok(Completion::Value(_))
        ));
        (engine, image)
    };
    let (mut a, one) = open(&first);
    let (mut b, two) = open(&second);
    assert_eq!(value(&mut a, "read()"), "13");
    assert_eq!(value(&mut b, "read()"), "21");
    assert_eq!(one.stats().misses, 1);
    assert_eq!(two.stats().misses, 1);
    let source = input(55);
    let failed = opened(&source, STORE_BLOCK);
    let unit = failed.parsed.units[0].data.split_ast().unwrap();
    let functions = unit.all_functions().unwrap();
    source.unavailable.set(true);
    let err = functions[0].ensure_body().unwrap_err();
    assert!(
        err.message.contains("image no longer available"),
        "{}",
        err.message
    );
    assert_eq!(failed.stats().cached_bytes, 0);
    assert!(functions[0].parsed_body().is_none());
    assert_eq!(value(&mut a, "read()"), "13");
}

#[test]
fn directory_rejects_mismatched_images_and_limits_before_execution() {
    let bytes = precompile("function f() {return 1}", SourceKind::Script).unwrap();
    for at in [0, 8, 16, 24, 32] {
        let mut copy = bytes.clone();
        copy[at] ^= 0x40;
        assert!(Streamed::open(Source::new(copy), StreamLimits::default()).is_err());
    }
    let source = Source::new(bytes);
    assert!(Streamed::open(
        source.clone(),
        StreamLimits {
            request_bytes: 1,
            ..Default::default()
        }
    )
    .is_err());
    let store = source.store();
    assert!(source
        .reads
        .borrow()
        .iter()
        .all(|r| r.end <= store.start || r.start >= store.end));
}

#[cfg(not(feature = "jit"))]
#[test]
fn dormant_import_cannot_bypass_the_native_feature_check() {
    let mut bundle = PrecompileBundle::new();
    bundle
        .add("start", "globalThis.started = true;", SourceKind::Script)
        .unwrap();
    bundle
        .add("later", "export const n = 2;", SourceKind::Module)
        .unwrap();
    bundle.units[1]
        .bytecode
        .as_mut()
        .unwrap()
        .extend_from_slice(&[0xbb; 1000]);
    let input = Source::new(bundle.finish());
    let result = Streamed::open(input, StreamLimits::default());
    assert!(matches!(result, Err(message) if message.contains("jit feature")));
}

#[test]
fn imports_retain_offsets_without_reading_unrelated_headers() {
    let mut bundle = PrecompileBundle::new();
    let main = CompiledUnit::compile(
        "import { inc } from './calc.js'; globalThis.answer=inc(41);",
        SourceKind::Module,
    )
    .unwrap();
    let lib =
        CompiledUnit::compile("export function inc(x){return x+1;}", SourceKind::Module).unwrap();
    let a = bundle.add_compiled("main.js", main).unwrap();
    let b = bundle.add_compiled("calc.js", lib).unwrap();
    bundle.link(a, "./calc.js", b).unwrap();
    bundle
        .add(
            "cold.js",
            "export function cold(){return 55;}",
            SourceKind::Module,
        )
        .unwrap();
    bundle.set_entry("main.js").unwrap();
    let source = Source::new(bundle.finish());
    let meta = lumen_common::aot::Container::parse(&source.bytes).unwrap();
    let cold = meta
        .sections
        .iter()
        .filter(|s| s.kind == SEC_AST)
        .nth(2)
        .unwrap()
        .data;
    let start = cold.as_ptr() as usize - source.bytes.as_ptr() as usize;
    let end = start + cold.len();
    let image = opened(&source, STORE_BLOCK);
    let mut engine = Engine::new();
    assert!(matches!(
        engine.load_streamed(&image),
        Ok(Completion::Value(_))
    ));
    assert_eq!(value(&mut engine, "answer"), "42");
    assert!(source
        .reads
        .borrow()
        .iter()
        .all(|r| r.end <= start || r.start >= end));
    drop(image);
    assert!(matches!(
        engine.eval_module(
            "import { cold } from 'aot:/cold.js';globalThis.after=cold();",
            "later",
            |_, _| None
        ),
        Ok(Completion::Value(_))
    ));
    assert_eq!(value(&mut engine, "after"), "55");
    assert!(source
        .reads
        .borrow()
        .iter()
        .any(|r| r.start == start && r.end == end));
}

#[test]
fn engine_skips_unused_bodies_and_propagates_read_errors() {
    for tier in [Tier::Interp, Tier::Bytecode] {
        let source = Source::new(
            precompile(
                &format!(
                    "function hot(x){{return x+1}} function cold(){{return '{}'}}",
                    "q".repeat(STORE_BLOCK * 7)
                ),
                SourceKind::Script,
            )
            .unwrap(),
        );
        let image = opened(&source, STORE_BLOCK);
        let mut engine = Engine::new();
        engine.set_tier(tier);
        assert!(matches!(
            engine.load_streamed(&image),
            Ok(Completion::Value(_))
        ));
        assert_eq!(image.stats().misses, 0);
        assert_eq!(value(&mut engine, "hot(41)"), "42");
        assert_eq!(image.stats().misses, 1);
        image.clear_cache();
        source.unavailable.set(true);
        assert!(matches!(engine.eval("cold()", false),
            Ok(Completion::Throw { name, message }) if name == "SyntaxError" && message.contains("image no longer available")));
    }
}

#[test]
fn scope_prefetch_keeps_compilation_available_without_changing_results() {
    let source = Source::new(
        precompile(
            "function add(x){return x+1} function later(){return add(41)}",
            SourceKind::Script,
        )
        .unwrap(),
    );
    let image = opened(&source, STORE_BLOCK).with_scope_prefetch();
    let mut engine = Engine::new();
    engine.set_tier(Tier::Bytecode);
    engine.set_tier_threshold(0);
    assert_eq!(image.stats().misses, 0);
    assert!(matches!(
        engine.load_streamed(&image),
        Ok(Completion::Value(_))
    ));
    assert!(image.stats().misses > 0);
    image.clear_cache();
    source.unavailable.set(true);
    assert_eq!(value(&mut engine, "later()"), "42");
}
