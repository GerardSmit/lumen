//! `Runtime::set_heap_limit` against hostile scripts, measured with a counting allocator, so this is a
//! binary of its own.

use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_luau::obj::{collect_garbage, live_objects, new_native, new_table, table, table_mut};
use lumen_luau::table::Table;
use lumen_luau::{Progress, Runtime, Script, Value};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

#[global_allocator]
static ALLOC: Counting = Counting;
struct Counting;

fn count(bytes: isize) {
    let _ = LIVE.try_with(|live| {
        live.set(live.get() + bytes);
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

// SAFETY: everything goes to System; the counters allocate nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            count(layout.size() as isize);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if !p.is_null() {
            count(layout.size() as isize);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        count(-(layout.size() as isize));
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, size);
        if !p.is_null() {
            count(size as isize - layout.size() as isize);
        }
        p
    }
}

fn live() -> isize {
    LIVE.get()
}

/// Forget the peak so far; what is live now.
fn reset_peak() -> isize {
    PEAK.set(live());
    live()
}

const LIMIT: usize = 16 << 20;
const NO_MEMORY: &str = "not enough memory";

fn on_big_stack<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    std::thread::Builder::new()
        .stack_size(lumen_common::stack::MAIN_THREAD_STACK_SIZE)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

fn limited(limit: usize) -> Runtime {
    let mut rt = Runtime::new();
    rt.set_heap_limit(limit);
    rt
}

fn run(rt: &mut Runtime, src: &str) -> Result<Vec<Value>, String> {
    let f = rt.load(src.as_bytes(), "=test").map_err(|e| e.message())?;
    rt.run_main(f, &[]).map_err(|e| e.message())
}

#[track_caller]
fn passes(rt: &mut Runtime, src: &str) -> Vec<Value> {
    run(rt, src).unwrap_or_else(|e| panic!("{src}: {e}"))
}

#[track_caller]
fn number(rt: &mut Runtime, src: &str) -> f64 {
    match passes(rt, src)[..] {
        [Value::Num(n)] => n,
        ref v => panic!("{src}: {v:?}"),
    }
}

fn collect(rt: &mut Runtime) {
    rt.collect_gc().unwrap();
    rt.release_gc_memory();
}

/// Name, script and the error it has to fail with (`None`: any error).
const HOSTILE: &[(&str, &str, Option<&str>)] = &[
    ("strings kept", "local t = {} for i = 1, 1e7 do t[i] = ('x'):rep(1000) .. i end", Some(NO_MEMORY)),
    ("s = s .. s", "local s = 'x' for i = 1, 40 do s = s .. s end return #s", Some(NO_MEMORY)),
    ("s .. i kept", "local s, t = ('x'):rep(1000000), {} for i = 1, 4000 do t[i] = s .. i end return #t", Some(NO_MEMORY)),
    (
        "table.concat",
        "local s, t = ('x'):rep(1000000), {} for i = 1, 2000 do t[i] = s end return #table.concat(t)",
        Some(NO_MEMORY),
    ),
    (
        "string.format doubling",
        "local s = ('x'):rep(1000000) for i = 1, 20 do s = string.format('%s%s', s, s) end return #s",
        Some(NO_MEMORY),
    ),
    ("gsub with a string", "local s = ('x'):rep(2000) return #(s:gsub('x', ('y'):rep(1000000)))", Some(NO_MEMORY)),
    (
        "gsub with a table",
        "local s, r = ('x'):rep(2000), {x = ('y'):rep(1000000)} return #(s:gsub('x', r))",
        Some(NO_MEMORY),
    ),
    (
        "gsub with a function",
        "local s, y = ('x'):rep(2000), ('y'):rep(1000000) return #(s:gsub('x', function() return y end))",
        Some(NO_MEMORY),
    ),
    (
        "string.pack doubling",
        "local s = ('x'):rep(1000000) for i = 1, 20 do s = string.pack('s4s4', s, s) end return #s",
        Some(NO_MEMORY),
    ),
    ("string.split", "return #string.split(('/,'):rep(2000000), ',')", Some(NO_MEMORY)),
    ("string.byte", "local s = ('x'):rep(4000000) return string.byte(s, 1, -1)", None),
    ("string.rep huge", "return #(('x'):rep(1e8))", Some(NO_MEMORY)),
    ("string.rep beyond the longest string", "return #(('x'):rep(2e9))", None),
    ("table.create huge", "return #table.create(1e8, 1)", Some(NO_MEMORY)),
    ("buffer.create huge", "return buffer.len(buffer.create(5e8))", Some(NO_MEMORY)),
    ("buffers kept", "local t = {} for i = 1, 1000 do t[i] = buffer.create(1000000) end", Some(NO_MEMORY)),
    (
        "suspended coroutines",
        "local t = {} for i = 1, 1e6 do local c = coroutine.create(function() coroutine.yield() end)
         coroutine.resume(c) t[i] = c end",
        Some(NO_MEMORY),
    ),
    (
        "deep suspended coroutines",
        "local t = {} local function f(n) if n == 0 then coroutine.yield() else f(n - 1) end return 1 end
         for i = 1, 1e5 do local c = coroutine.create(f) coroutine.resume(c, 15000) t[i] = c end",
        Some(NO_MEMORY),
    ),
    ("closures", "local t = {} for i = 1, 1e8 do t[i] = function() return i end end", Some(NO_MEMORY)),
    ("tables", "local t = {} for i = 1, 1e8 do t[i] = {i, i, i} end", Some(NO_MEMORY)),
    ("string keys", "local t = {} for i = 1, 1e8 do t['k' .. i] = i end", Some(NO_MEMORY)),
    ("linked list", "local l for i = 1, 1e8 do l = {n = l} end", Some(NO_MEMORY)),
    (
        "table.clone kept",
        "local a, t = table.create(100000, 1), {} for i = 1, 4000 do t[i] = table.clone(a) end return #t",
        Some(NO_MEMORY),
    ),
    (
        "string.upper kept",
        "local s, t = ('x'):rep(5000000), {} for i = 1, 100 do t[i] = s:upper() end return #t",
        Some(NO_MEMORY),
    ),
    (
        "tables from varargs",
        "local t = {} local function r(...) t[#t + 1] = {...} return r(1, ...) end r()",
        Some(NO_MEMORY),
    ),
    (
        "loadstring results kept",
        "local t = {} for i = 1, 1e6 do local f = assert(loadstring('return function(a) local s = 0 \
         for i = 1, a do s = s + i * ' .. i .. ' end return s end'))() f(300) t[i] = f end",
        Some(NO_MEMORY),
    ),
    (
        "one huge source",
        "local f, e = loadstring('return {' .. ('{},'):rep(3000000) .. '}')
         if f then return 'compiled' end error(e)",
        None,
    ),
    (
        "error values kept",
        "local t = {} for i = 1, 1e7 do local message = ('x'):rep(10000) .. i
         local ok, e = pcall(error, message) t[i] = e end",
        Some(NO_MEMORY),
    ),
    (
        "table.sort in table.sort",
        "local list = table.create(100000, 1)
         local function sort(n)
             table.sort(list, function() if n > 0 then sort(n - 1) end n = 0 return false end)
         end
         sort(150)",
        Some(NO_MEMORY),
    ),
    (
        "gsub in gsub",
        "local function sub(n)
             return (('ab'):gsub('.', function(c)
                 if c == 'b' and n > 0 then return sub(n - 1) end
                 return ('x'):rep(1000000)
             end))
         end
         sub(150)",
        Some(NO_MEMORY),
    ),
    ("vectors kept", "local t = {} for i = 1, 1e8 do t[i] = vector.create(i, i, i) end", Some(NO_MEMORY)),
];

/// What a function of the library keeps while a function that it called runs or has yielded.
const HOSTILE_LUA: &[(&str, &str, Option<&str>)] = &[
    (
        "suspended gsub",
        "local kept = {}
         for i = 1, 1000 do
             kept[i] = coroutine.create(function()
                 return (('x'):rep(200000) .. i):gsub('x+', function(all) coroutine.yield() return all end)
             end)
             assert(coroutine.resume(kept[i]))
         end",
        Some(NO_MEMORY),
    ),
    (
        "suspended load",
        "local kept = {}
         for i = 1, 1000 do
             kept[i] = coroutine.create(function()
                 local n = 0
                 load(function() n = n + 1 if n == 5 then coroutine.yield() end return (' '):rep(50000) end)
             end)
             assert(coroutine.resume(kept[i]))
         end",
        Some(NO_MEMORY),
    ),
    (
        "format in __tostring",
        "local t, n, s = {}, 150, ('x'):rep(1000000)
         setmetatable(t, {__tostring = function() n = n - 1 return n > 0 and ('%s%s'):format(s, t) and 'x' or '' end})
         tostring(t)",
        Some(NO_MEMORY),
    ),
    ("a long line", "local s = ('x'):rep(4000000) print(s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s, s)", Some(NO_MEMORY)),
];

#[test]
fn hostile_scripts_fail_without_passing_the_limit_far() {
    let mut wrong = Vec::new();
    let of = |list: &'static [_], lua| list.iter().map(move |&(name, src, want)| (name, src, want, lua));
    for (name, src, want, lua) in of(HOSTILE, false).chain(of(HOSTILE_LUA, true)) {
        let (outcome, peak) = on_big_stack(move || {
            let mut rt = limited(LIMIT);
            if lua {
                rt.open_lua();
            }
            let base = reset_peak();
            let outcome = run(&mut rt, src).map(|v| format!("{v:?}"));
            (outcome, (PEAK.get() - base) as usize)
        });
        match outcome {
            Ok(v) => wrong.push(format!("{name}: returned {v}")),
            Err(e) if want.is_some_and(|w| !e.contains(w)) => wrong.push(format!("{name}: failed with {e}")),
            Err(_) => {}
        }
        if peak >= 3 * LIMIT {
            wrong.push(format!("{name}: peak of {} KB", peak >> 10));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn garbage_does_not_count_against_the_limit() {
    let cases = [
        "local s for i = 1, 100 do s = ('x'):rep(1000000) .. i end",
        "for i = 1, 2000 do local a = {('x'):rep(100000) .. i} a.a = a end",
        "for i = 1, 2000 do
             local c = coroutine.create(function() local big = ('x'):rep(100000) .. i coroutine.yield() return big end)
             coroutine.resume(c)
         end",
        "for i = 1, 20000 do local f = loadstring('return function(a) return a + ' .. i .. ' end')() f(i) end",
        "local weak = setmetatable({}, {__mode = 'v'}) for i = 1, 2000 do weak[i] = {('x'):rep(100000) .. i} end",
    ];
    for src in cases {
        on_big_stack(move || {
            passes(&mut limited(LIMIT), src);
        });
    }
}

#[test]
fn a_script_goes_on_after_it_catches_the_error_and_lets_go() {
    on_big_stack(|| {
        let got = number(
            &mut limited(LIMIT),
            "local t = {}
             local ok, e = pcall(function() for i = 1, 1e7 do t[i] = ('x'):rep(1000) .. i end end)
             t = nil
             assert(not ok and string.find(e, 'not enough memory'), e)
             local s = ('y'):rep(8000000)
             return #s",
        );
        assert_eq!(got, 8_000_000.0);
    });
}

/// Scripts that are paused in a function of the library, each with a copy of the list.
#[test]
fn what_a_paused_native_keeps_counts() {
    on_big_stack(|| {
        let mut rt = limited(LIMIT);
        let budget = TickBudget::new(0, WhenSpent::Pause);
        budget.count_time(false);
        rt.set_tick_budget(Some(budget.clone()));
        let load = |rt: &mut Runtime, src: &str| rt.load(src.as_bytes(), "=test").unwrap_or_else(|e| panic!("{}", e.message()));
        passes(&mut rt, "list = table.create(50000, 1) function sort() table.sort(list, function(a, b) return a < b end) end");
        let before = rt.heap_used();
        let mut scripts = Vec::new();
        let failure = loop {
            let script = Script::new(load(&mut rt, "sort()"));
            budget.refill(0);
            budget.refill(150_000);
            match script.resume(&mut rt, &[]) {
                Ok(Progress::Paused) => scripts.push(script),
                Ok(other) => panic!("{other:?}"),
                Err(e) => break e,
            }
            assert!(rt.heap_used() >= before + scripts.len() * 800_000, "{} scripts, {}", scripts.len(), rt.heap_used());
            assert!(scripts.len() < 25, "is not refused");
        };
        assert!(failure.message().contains(NO_MEMORY), "{}", failure.message());
        assert!(scripts.len() > 10, "{} scripts", scripts.len());
        // Those that wait go on.
        scripts.truncate(3);
        for script in scripts {
            while let Progress::Paused = script.resume(&mut rt, &[]).unwrap_or_else(|e| panic!("{}", e.message())) {
                budget.refill(1_000_000);
            }
        }
        collect(&mut rt);
        assert!(rt.heap_used() < before + 100_000, "{} before, {} after", before, rt.heap_used());
    });
}

const TWELVE_MB: &str = "keep = {} for i = 1, 12 do keep[i] = string.rep(string.char(i), 1000000) end";

#[test]
fn a_runtime_that_is_full_leaves_another_one_alone() {
    on_big_stack(|| {
        let mut full = limited(LIMIT);
        let mut other = limited(LIMIT);
        passes(&mut other, "small = {1, 2, 3}");
        let used = other.heap_used();
        let error = run(&mut full, "keep = {} for i = 1, 1e7 do keep[i] = ('x'):rep(1000) .. i end").unwrap_err();
        assert_eq!(error, NO_MEMORY);
        assert_eq!(other.heap_used(), used);
        assert_eq!(number(&mut other, "return #('z'):rep(1000000) + small[3]"), 1_000_003.0);
    });
}

#[test]
fn each_runtime_has_the_whole_of_its_limit() {
    on_big_stack(|| {
        let mut a = limited(LIMIT);
        let mut b = limited(LIMIT);
        passes(&mut a, TWELVE_MB);
        passes(&mut b, TWELVE_MB);
        assert!(a.heap_used() > 11_000_000 && b.heap_used() > 11_000_000);
        assert_eq!(number(&mut a, "return #keep[12]"), 1_000_000.0);
    });
}

#[test]
fn what_the_host_makes_within_a_runtime_counts_for_it() {
    on_big_stack(|| {
        let mut a = limited(LIMIT);
        let mut b = limited(LIMIT);
        passes(&mut a, "x = 1");
        let (a_used, b_used) = (a.heap_used(), b.heap_used());
        b.within(|b| {
            let list = new_table(Table::new());
            for i in 1..=800 {
                table_mut(list.as_table().unwrap()).set_int(i, Value::str(vec![b'x'; 10_000]));
            }
            b.set_global("host", list);
        });
        assert!(b.heap_used() >= b_used + 8_000_000);
        assert_eq!(a.heap_used(), a_used);
        let error = run(&mut b, "return #('y'):rep(12000000)").unwrap_err();
        assert_eq!(error, NO_MEMORY);
        assert_eq!(number(&mut a, "return #('y'):rep(12000000)"), 12_000_000.0);
    });
}

#[test]
fn a_call_into_a_runtime_counts_for_it_after_another_one_ran() {
    on_big_stack(|| {
        let mut a = limited(LIMIT);
        let mut b = limited(LIMIT);
        passes(&mut b, "function fill(n) keep = {} for i = 1, n do keep[i] = {('x'):rep(10000) .. i} end end");
        let fill = b.get_global("fill");
        passes(&mut a, "x = 1");
        let (a_used, b_used) = (a.heap_used(), b.heap_used());
        b.call(&fill, &[Value::Num(800.0)]).unwrap_or_else(|e| panic!("{}", e.message()));
        assert!(b.heap_used() >= b_used + 8_000_000);
        assert_eq!(a.heap_used(), a_used);
        passes(&mut a, "x = 2");
        let error = b.call(&fill, &[Value::Num(1e7)]).unwrap_err();
        assert_eq!(error.message(), NO_MEMORY);
    });
}

#[test]
fn arguments_that_a_function_does_not_read_go_with_the_call() {
    let cases = [
        "local t = setmetatable({}, {__newindex = function() return debug.traceback() end}) t.x = ('x'):rep(4000000)",
        "local t = setmetatable({}, {__newindex = function() return math.random() end}) t.x = ('x'):rep(4000000)",
        "pcall(function() return debug.traceback() end, 1, 2, ('x'):rep(4000000))",
        "pcall(function() return error('') end, 1, 2, 3, 4, ('x'):rep(4000000))",
        "local function g() return debug.traceback() end
         local function f(...) g(...) end
         for i = 1, 5000 do f(1, 2, i) end
         f(1, 2, 3, 4, ('x'):rep(4000000))",
        "coroutine.wrap(function() return debug.traceback() end)(1, 2, ('x'):rep(4000000))",
        "coroutine.resume(coroutine.create(function() return error('') end), 1, 2, 3, 4, ('x'):rep(4000000))",
    ];
    for src in cases {
        on_big_stack(move || {
            let mut rt = Runtime::new();
            passes(&mut rt, "local a = 1");
            collect(&mut rt);
            let used = live();
            passes(&mut rt, src);
            collect(&mut rt);
            let left = live() - used;
            assert!(left < 1 << 20, "{src}: {left} bytes left");
        });
    }
}

#[test]
fn heap_used_is_close_to_what_the_allocator_gave_out() {
    let cases = [
        ("strings", "keep = {} for i = 1, 2000 do keep[i] = string.rep('x', 2000) .. i end"),
        ("tables", "keep = {} for i = 1, 20000 do keep[i] = {i, i, i, x = i} end"),
        ("closures", "keep = {} for i = 1, 20000 do keep[i] = function() return i end end"),
        (
            "coroutines",
            "keep = {} for i = 1, 2000 do local c = coroutine.create(function(a) coroutine.yield() return a end)
             coroutine.resume(c, i) keep[i] = c end",
        ),
        (
            "loaded functions",
            "keep = {} for i = 1, 1000 do keep[i] = loadstring('return function(a) return a + ' .. i .. ' end')() end",
        ),
        ("buffers", "keep = {} for i = 1, 200 do keep[i] = buffer.create(10000) end"),
        (
            "concatenations",
            "keep = {} local base = ('a'):rep(100000)
             for i = 1, 50 do local s = base .. ('b'):rep(1000) local n = #s:upper() keep[i] = s end",
        ),
        ("a long text that is gone", "local s = ('x'):rep(4000000) for i = 1, 3 do local t = s .. i .. s end"),
    ];
    let mut wrong = Vec::new();
    for (name, src) in cases {
        let (held, given) = on_big_stack(move || {
            // Fills the caches that the thread keeps.
            passes(&mut Runtime::new(), src);
            let mut rt = Runtime::new();
            let f = rt.load(src.as_bytes(), "=test").unwrap_or_else(|e| panic!("{}", e.message()));
            collect(&mut rt);
            let (used, allocated) = (rt.heap_used(), live());
            rt.run_main(f, &[]).unwrap_or_else(|e| panic!("{}", e.message()));
            collect(&mut rt);
            let allocated = live() - allocated;
            (rt.heap_used() as isize - used as isize, allocated)
        });
        if (held - given).abs() > given / 4 + (64 << 10) {
            wrong.push(format!("{name}: heap_used grew by {held}, the allocator by {given}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn suspended_coroutines_that_refer_to_themselves_are_collected() {
    on_big_stack(|| {
        let mut rt = limited(LIMIT);
        let objects = |rt: &mut Runtime| {
            rt.within(|rt| {
                rt.collect_gc().unwrap();
                live_objects()
            })
        };
        let before = objects(&mut rt);
        passes(
            &mut rt,
            "for i = 1, 2000 do
                 local co
                 co = coroutine.create(function()
                     local me, big = co, ('x'):rep(100000) .. i
                     coroutine.yield()
                     return me, big
                 end)
                 coroutine.resume(co)
             end",
        );
        let left = objects(&mut rt) - before;
        assert!(left < 100, "{left} objects left");
    });
}

#[test]
fn a_dropped_runtime_gives_its_memory_back() {
    on_big_stack(|| {
        let round = || {
            let mut rt = limited(LIMIT);
            passes(
                &mut rt,
                "keep = {} for i = 1, 2000 do local t = {('x'):rep(2000) .. i} t.t = t keep[i] = t end
                 local co = coroutine.create(function() coroutine.yield() end) coroutine.resume(co)
                 keep.co = co",
            );
        };
        round();
        let base = live();
        for k in 0..20 {
            round();
            let left = live() - base;
            assert!(left < 1 << 20, "round {k}: {left} bytes left");
        }
    });
}

#[test]
fn values_that_the_host_keeps_outlive_their_runtime() {
    on_big_stack(|| {
        let mut rt = limited(LIMIT);
        passes(&mut rt, "keep = {name = 'abc', list = {1, 2, 3}} text = ('y'):rep(1000)");
        let (kept, text) = (rt.get_global("keep"), rt.get_global("text"));
        drop(rt);
        let check = || {
            let Value::Table(t) = &kept else { panic!("{kept:?}") };
            assert!(table(t).get_str(b"name").raw_eq(&Value::str("abc")));
            let list = table(t).get_str(b"list");
            assert!(matches!(table(list.as_table().unwrap()).get_int(3), Value::Num(3.0)));
            assert!(text.raw_eq(&Value::str("y".repeat(1000))));
        };
        check();
        let mut next = limited(LIMIT);
        passes(&mut next, "local t = {} for i = 1, 10000 do t[i] = {('z'):rep(100) .. i} end");
        collect(&mut next);
        check();
        drop(next);
        check();
    });
}

#[test]
fn a_runtime_does_not_take_over_the_limits_of_one_that_is_gone() {
    on_big_stack(|| {
        let mut small = limited(256 << 10);
        small.set_alloc_limit(64 << 10);
        passes(&mut small, "x = 1");
        drop(small);
        let grow = "local t = {} for i = 1, 1e5 do t[i] = {i} end return #t + #('x'):rep(1000000)";
        assert_eq!(number(&mut Runtime::new(), grow), 1_100_000.0);
    });
}

#[test]
fn what_the_host_keeps_of_a_runtime_does_not_count_for_another_one() {
    on_big_stack(|| {
        let mut other = limited(LIMIT);
        passes(&mut other, "x = 1");
        let used = other.heap_used();
        let mut gone = limited(LIMIT);
        passes(&mut gone, "keep = {} for i = 1, 50000 do keep[i] = {i} end keep.keep = keep");
        let kept = gone.get_global("keep");
        other.within(|_| drop(gone));
        assert!(other.heap_used() <= used + 1024, "{} bytes, {used} before", other.heap_used());
        let next = limited(LIMIT);
        assert!(next.heap_used() < 1 << 20);
        assert!(matches!(table(kept.as_table().unwrap()).get_int(7), Value::Table(_)));
        let before = live();
        drop(kept);
        drop(next);
        assert!(live() < before - 4_000_000, "{} bytes given back", before - live());
    });
}

#[test]
fn tables_of_two_runtimes_that_refer_to_each_other_stay() {
    on_big_stack(|| {
        let mut a = limited(LIMIT);
        let mut b = limited(LIMIT);
        passes(&mut b, "outer = {inner = {name = 'b'}}");
        let outer = b.get_global("outer");
        b.set_global("outer", Value::Nil);
        a.set_global("theirs", outer);
        for _ in 0..3 {
            for rt in [&mut a, &mut b] {
                rt.within(|_| collect_garbage());
                collect(rt);
            }
        }
        assert!(matches!(&passes(&mut a, "return theirs.inner.name")[..], [Value::Str(s)] if s.as_bytes() == b"b"));
    });
}

#[test]
fn a_runtime_can_be_used_after_a_native_panicked_in_a_coroutine() {
    on_big_stack(|| {
        let mut rt = limited(LIMIT);
        rt.set_global("explode", new_native("explode", |_, _, _| panic!("on purpose"), Vec::new()));
        let src = "coroutine.wrap(function() coroutine.wrap(function() explode() end)() end)()";
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut rt, src)));
        assert!(panicked.is_err());
        assert!(rt.heap_used() < 1 << 20);
        collect(&mut rt);
        assert_eq!(number(&mut rt, "return coroutine.wrap(function() return #('x'):rep(1000) end)()"), 1000.0);
    });
}

#[test]
fn a_runtime_can_be_kept_until_its_thread_ends() {
    thread_local!(static RUNTIME: RefCell<Option<Runtime>> = const { RefCell::new(None) });
    on_big_stack(|| {
        RUNTIME.with(|kept| {
            let mut rt = limited(LIMIT);
            passes(
                &mut rt,
                "keep = {} keep.keep = keep co = coroutine.create(function() coroutine.yield() end)
                 coroutine.resume(co)",
            );
            *kept.borrow_mut() = Some(rt);
        });
    });
}

#[test]
fn the_allocation_limit_is_of_one_runtime() {
    on_big_stack(|| {
        let mut narrow = Runtime::new();
        let mut free = Runtime::new();
        narrow.set_alloc_limit(1 << 20);
        let src = "return #('x'):rep(4000000)";
        assert_eq!(number(&mut free, src), 4_000_000.0);
        assert_eq!(run(&mut narrow, src).unwrap_err(), NO_MEMORY);
        assert_eq!(number(&mut free, src), 4_000_000.0);
    });
}

#[test]
fn leaf_natives_in_a_hot_loop_get_room_from_a_collection() {
    let src = "local function f()
                   local s = string.rep('x', 100000)
                   local b = buffer.create(100000)
                   return #s + buffer.len(b)
               end
               local total = 0
               for i = 1, 5000 do total += f() end
               return total";
    for native in [false, true] {
        on_big_stack(move || {
            let mut rt = limited(LIMIT);
            #[cfg(feature = "jit")]
            {
                rt.native_all = native;
            }
            #[cfg(not(feature = "jit"))]
            let _ = native;
            assert_eq!(number(&mut rt, src), 1e9);
        });
    }
}

#[test]
fn a_string_longer_than_any_can_be_is_refused_without_a_limit() {
    on_big_stack(|| {
        let error = run(&mut Runtime::new(), "local s = ('x'):rep(2 ^ 27) local t = s .. s .. s return #t")
            .unwrap_err();
        assert!(error.contains("string length overflow"), "{error}");
    });
}

fn list(n: usize, item: impl Fn(usize) -> String, separator: &str) -> String {
    (1..=n).map(item).collect::<Vec<_>>().join(separator)
}

fn locals(prefix: &str, n: usize) -> String {
    list(n, |i| format!("local {prefix}{i} = {i}"), " ")
}

fn compile_error(src: &str) -> String {
    match Runtime::new().load(src.as_bytes(), "=test") {
        Ok(_) => panic!("compiled: {}", &src[..src.len().min(200)]),
        Err(e) => e.message(),
    }
}

#[test]
fn a_function_has_at_most_200_locals() {
    on_big_stack(|| {
        passes(&mut Runtime::new(), &locals("a", 200));
        let closed = format!("{} do {} end do {} end", locals("a", 150), locals("b", 50), locals("c", 50));
        passes(&mut Runtime::new(), &closed);
        passes(&mut Runtime::new(), &locals("constants_need_no_register", 201));
        // A local counts up to where it is used last.
        let used = |n: usize| format!("{} {}", list(n, |i| format!("local a{i} = _G"), " "), list(n, |i| format!("a{i}.x = 1"), " "));
        passes(&mut Runtime::new(), &used(200));
        let error = compile_error(&used(201));
        assert!(error.contains("Out of local registers when trying to allocate a201"), "{error}");
        assert!(error.contains("exceeded limit 200"), "{error}");
    });
}

#[test]
fn a_function_has_at_most_200_upvalues() {
    on_big_stack(|| {
        let uses = list(199, |i| format!("_G.x = a{i}"), " ");
        let src = format!(
            "{} local function middle() local b, c = 1, 2 return function() {uses} _G.x = b _G.x = c end end",
            locals("a", 199)
        );
        let error = compile_error(&src);
        assert!(error.contains("Out of upvalue registers"), "{error}");
        assert!(error.contains("exceeded limit 200"), "{error}");
    });
}

#[test]
fn calls_and_concatenations_are_limited_by_the_registers() {
    on_big_stack(|| {
        let ones = |n| list(n, |_| "1".into(), ", ");
        let call = format!("local function f() end\n\nf({})", ones(300));
        let concat = format!("local x = 'a'\n\nreturn {}", list(300, |_| "x".into(), " .. "));
        for src in [call, concat] {
            let error = compile_error(&src);
            assert!(error.contains(":3: Out of registers when trying to allocate"), "{error}");
        }
        let wide = format!("local function f(...) return select('#', ...) end return f({})", ones(250));
        assert_eq!(number(&mut Runtime::new(), &wide), 250.0);
    });
}

#[test]
fn a_call_with_very_many_arguments_is_refused_quickly() {
    on_big_stack(|| {
        let start = Instant::now();
        passes(
            &mut Runtime::new(),
            "local f, e = loadstring('f(' .. ('1,'):rep(99999) .. '1)') assert(f == nil and type(e) == 'string', e)",
        );
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    });
}
