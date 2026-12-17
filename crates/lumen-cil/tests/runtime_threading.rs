//! Managed threads sharing the cooperative CIL scheduler.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn exercise(name: &str, source: &str) {
    let Some(dll) = dotnet::build(name, source) else { return };
    run(&dll);
}

fn run(dll: &std::path::Path) {
    for &mode in dotnet::MODES {
        let run = dotnet::run(dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[test]
fn explicit_collections_allow_started_threads_to_progress_before_join() {
    exercise("cil-collect-threads", r#"
using System;
using System.Threading;
class Program {
    static readonly Mutex guard = new Mutex();
    [ThreadStatic] static int local;
    static volatile int completed;
    static int sum;

    static void Work() {
        int initial = local;
        local = Environment.CurrentManagedThreadId;
        guard.WaitOne();
        try {
            if (initial == 0 && local == Thread.CurrentThread.ManagedThreadId) sum += local;
            completed++;
        } finally {
            guard.ReleaseMutex();
        }
    }

    static int Main() {
        local = 123;
        int parent = Environment.CurrentManagedThreadId;
        var a = new Thread(Work);
        var b = new Thread(Work);
        var c = new Thread(Work);
        int expected = a.ManagedThreadId + b.ManagedThreadId + c.ManagedThreadId;
        a.Start(); b.Start(); c.Start();
        // Bound the loop so a scheduler that starves all workers fails
        // directly. Do not let a subsequent blocking wait mask the bug.
        for (int i = 0; i < 16 && completed != 3; i++) GC.Collect();
        if (completed != 3) return 1;
        a.Join(); b.Join(); c.Join();
        if (sum != expected || completed != 3) return 2;
        if (Environment.CurrentManagedThreadId != parent || local != 123) return 3;
        guard.Dispose();
        return 0;
    }
}
"#);
}

#[test]
fn a_recursive_mutex_excludes_other_managed_threads_and_transfers_on_abandonment() {
    exercise("cil-mutex-ownership", r#"
using System;
using System.Threading;
class Program {
    static int Main() {
        using var mutex = new Mutex(true);
        using var ready = new AutoResetEvent(true);
        if (!mutex.WaitOne(0)) return 1;
        mutex.ReleaseMutex(); // still owned from construction
        int seen = 0;
        var other = new Thread(() => {
            if (mutex.WaitOne(0)) return;
            if (WaitHandle.WaitAll(new WaitHandle[] { ready, mutex }, 0)) return;
            if (WaitHandle.WaitAny(new WaitHandle[] { mutex, ready }, 0) != 1) return;
            try { mutex.ReleaseMutex(); }
            catch (ApplicationException) { seen = 1; }
        });
        other.Start();
        other.Join();
        if (seen != 1) return 2;
        mutex.ReleaseMutex();
        var owner = new Thread(() => {
            if (mutex.WaitOne(0) && mutex.WaitOne(0)) seen = 2;
            // Exit while holding both levels.
        });
        owner.Start();
        owner.Join();
        if (seen != 2) return 3;
        try { mutex.WaitOne(0); return 4; }
        catch (AbandonedMutexException) { mutex.ReleaseMutex(); }
        if (!mutex.WaitOne(0)) return 5;
        mutex.ReleaseMutex();
        return 0;
    }
}
"#);
}

#[test]
fn joins_resume_the_correct_stack_and_leave_busy_workers_runnable() {
    let Some(dll) = dotnet::build("cil-thread-slices", r#"
using System;
using System.Runtime.CompilerServices;
using System.Threading;
struct State { public object Owner; public int Count; }
class Program {
    [ThreadStatic] static int local;
    static volatile bool running, stop, ping;
    static volatile int result, interrupted;
    static void Busy() {
        var saved = Thread.CurrentThread;
        int id = saved.ManagedThreadId;
        local = id;
        State state = new State { Owner = saved };
        ref int count = ref state.Count;
        long before = GC.GetAllocatedBytesForCurrentThread();
        try { throw new ArgumentException("parked"); }
        catch (ArgumentException) {
            try {
                running = true;
                while (!stop) count++;
            } finally {
                if (ReferenceEquals(state.Owner, Thread.CurrentThread) && count != 0 &&
                    local == id && GC.GetAllocatedBytesForCurrentThread() >= before)
                    result = 1;
            }
        }
        GC.KeepAlive(state.Owner);
    }
    static void Sleep() {
        ping = true;
        try { Thread.Sleep(Timeout.Infinite); }
        catch (ThreadInterruptedException) { interrupted = 1; }
    }
    static int Main() {
        local = 123;
        var spin = new Thread(Busy);
        if (spin.IsAlive) return 1;
        try { spin.Join(0); return 2; } catch (ThreadStateException) {}
        spin.IsBackground = true;
        spin.Start();
        try {
            if (spin.Join(1)) return 3;
            while (!running) Thread.Sleep(1);
            var sleeper = new Thread(Sleep);
            sleeper.Start();
            while (!ping) Thread.Sleep(1);
            GC.Collect();
            if (sleeper.Join(2) || !sleeper.IsAlive) return 4;
            sleeper.Interrupt();
            if (!sleeper.Join(5000) || interrupted != 1 || sleeper.IsAlive) return 5;
            if (!spin.IsAlive || local != 123) return 6;
        } finally { stop = true; }
        if (!spin.Join(5000) || result != 1 || spin.IsAlive || !spin.Join(0)) return 7;
        if (local != 123) return 8;
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn foreground_threads_complete_before_process_exit() {
    let Some(dll) = dotnet::build("cil-join-process", r#"
using System;
using System.Threading;
class Program {
    static void Main() {
        Environment.ExitCode = 1;
        new Thread(() => {
            Thread.Sleep(4);
            Environment.ExitCode = 0;
        }).Start();
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn workers_can_wait_for_handles_and_for_each_other_while_the_parent_runs() {
    let Some(dll) = dotnet::build("cil-thread-gates", r#"
using System;
using System.Threading;
using System.Runtime.CompilerServices;
class Program {
    static readonly ManualResetEvent first = new(false), second = new(false), never = new(false);
    static readonly AutoResetEvent gate = new(false);
    static volatile int entered, seen, joined;
    static Thread target;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void WaitForStart() {
        while (entered == 0) { }
    }
    static void WaitOnGate() {
        var owner = new object();
        var handles = new WaitHandle[] { never, gate };
        entered = 1;
        first.Set();
        int i = WaitHandle.WaitAny(handles, 5000);
        if (i == 1 && !gate.WaitOne(0)) seen = i;
        GC.KeepAlive(owner);
    }
    static void Follow() {
        if (target.Join(1)) return;
        second.Set();
        if (target.Join(5000) && seen == 1) joined = 1;
    }
    static int Main() {
        target = new Thread(WaitOnGate) { IsBackground = true };
        target.Start();
        WaitForStart();
        if (!first.WaitOne(5000)) return 1;
        var follower = new Thread(Follow) { IsBackground = true };
        follower.Start();
        if (!second.WaitOne(5000)) return 2;
        GC.Collect();
        if (seen != 0 || !target.IsAlive) return 3;
        gate.Set();
        if (!follower.Join(5000) || !target.Join(5000)) return 4;
        if (joined != 1 || seen != 1 || gate.WaitOne(0)) return 5;
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn interrupt_is_delivered_once_to_the_waiter_including_the_main_thread() {
    let Some(dll) = dotnet::build("cil-thread-interrupt", r#"
using System;
using System.Threading;
class Program {
    static Thread parent;
    static volatile int observed;
    static readonly ManualResetEvent ready = new(false), gate = new(false);
    static void Child() {
        ready.Set();
        try { gate.WaitOne(5000); }
        catch (ThreadInterruptedException) { observed++; }
        Thread.Sleep(0);
        parent.Interrupt();
    }
    static int Main() {
        parent = Thread.CurrentThread;
        var child = new Thread(Child) { IsBackground = true };
        child.Start();
        if (!ready.WaitOne(5000)) return 1;
        child.Interrupt();
        try { Thread.Sleep(5000); return 2; }
        catch (ThreadInterruptedException) {}
        Thread.Sleep(0);
        if (!child.Join(5000) || observed != 1) return 3;
        try { Thread.Sleep(-2); return 4; }
        catch (ArgumentOutOfRangeException) {}
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn class_initialization_keeps_partial_statics_on_the_owner_during_polls_and_collections() {
    let Some(dll) = dotnet::build("cil-thread-initializers", r#"
using System;
using System.Threading;

class Program {
    [ThreadStatic] public static int Marker;
    public static int Starts, RelayId, Observed, BrokenObserved;
    public static Thread Reader, BrokenReader;
    public static readonly object Gate = new();
    public static bool Pulsed;

    public static void Relay() {
        RelayId = Marker == 0 ? Environment.CurrentManagedThreadId : -1;
        Marker = -1;
        GC.Collect();
        lock (Gate) {
            Pulsed = true;
            Monitor.Pulse(Gate);
        }
    }

    public static void Observe() => Observed = Published.Value;

    public static void ObserveFailure() {
        try { BrokenObserved = Broken.Value; }
        catch (TypeInitializationException) { BrokenObserved = 1; }
    }

    static int Main() {
        int owner = Environment.CurrentManagedThreadId;
        Marker = 73;
        if (Published.Value != 42 || Starts != 1) return 1;
        if (!Reader.Join(5000) || Observed != 42) return 2;
        if (RelayId <= 0 || RelayId == owner || Marker != 73) return 3;
        try { return Broken.Value; }
        catch (TypeInitializationException) { }
        if (!BrokenReader.Join(5000) || BrokenObserved != 1) return 4;
        return Environment.CurrentManagedThreadId == owner && Marker == 73 ? 0 : 5;
    }
}

static class Nested {
    public static readonly int Offset;
    static Nested() {
        GC.Collect();
        Offset = 29;
    }
}

static class Published {
    public static readonly int Value;
    static int RecursiveRead() => Value;

    static Published() {
        Program.Starts++;
        Value = 13;
        if (RecursiveRead() != 13) throw new Exception("same-thread recursion");

        // Explicit waits can run an unrelated thread. They must restore
        // the initializer's identity and protection when they return.
        var relay = new Thread(Program.Relay);
        lock (Program.Gate) {
            relay.Start();
            while (!Program.Pulsed)
                if (!Monitor.Wait(Program.Gate, 5000)) throw new TimeoutException();
        }
        if (!relay.Join(5000) || Program.Marker != 73) throw new Exception("lost owner");

        Program.Reader = new Thread(Program.Observe);
        Program.Reader.Start();
        int offset = Nested.Offset;
        GC.Collect();
        Thread.SpinWait(128);
        Thread.Yield();
        Thread.Sleep(0);
        GC.Collect();
        Value += offset;
    }
}

static class Broken {
    public static readonly int Value;
    static Broken() {
        Value = 23;
        Program.BrokenReader = new Thread(Program.ObserveFailure);
        Program.BrokenReader.Start();
        GC.Collect();
        throw new InvalidOperationException();
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn class_waiters_retry_fields_addresses_and_warmed_calls_after_a_main_thread_wait() {
    let Some(dll) = dotnet::build("cil-thread-class-wait", r#"
using System;
using System.Threading;
using System.Runtime.CompilerServices;

class Program {
    static readonly AutoResetEvent entering = new(false);
    static readonly Thread[] threads = new Thread[5];
    static int loaded, addressed, called, constructed;
    public static volatile int Published;

    public static void Start(int i, ThreadStart run) {
        var thread = threads[i] = new Thread(run) { IsBackground = true };
        thread.Start();
        if (!entering.WaitOne(5000) || thread.Join(5)) throw new Exception("escaped initializer");
    }

    public static void Load() {
        entering.Set();
        loaded = State.Value;
    }
    public static void Store() {
        entering.Set();
        State.Saved = 40;
    }
    public static void Address() {
        entering.Set();
        ref int n = ref State.Counter;
        addressed = ++n;
    }
    public static void Call() {
        var token = new object();
        int n = 18;
        entering.Set();
        ref int slot = ref State.Increment(token, ref n);
        slot += 3;
        called = n;
    }
    public static void Construct() {
        entering.Set();
        constructed = new State().Snapshot;
    }
    static int Main() {
        if (State.Value != 42) return 1;
        foreach (var t in threads) if (!t.Join(5000)) return 2;
        if (loaded != 42 || State.Saved != 40 || addressed != 10 || State.Counter != 10) return 3;
        if (called != 22 || constructed != 1) return 4;
        return 0;
    }
}

class State {
    public static int Value, Counter, Saved;
    public readonly int Snapshot;
    public State() { Snapshot = Program.Published; }
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static ref int Increment(object token, ref int slot) {
        GC.Collect();
        if (token != null) slot += Program.Published;
        return ref slot;
    }
    static State() {
        // Successful reentry must not install a callable body on the
        // public method that lets another worker bypass this guard.
        int n = 0;
        Increment(new object(), ref n);
        if (n != 0 || new State().Snapshot != 0) throw new Exception();
        Program.Start(0, Program.Load);
        Program.Start(1, Program.Store);
        Program.Start(2, Program.Address);
        Program.Start(3, Program.Call);
        Program.Start(4, Program.Construct);
        GC.Collect();
        Value = 42;
        Counter = 9;
        Saved = -1;
        Program.Published = 1;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn a_worker_can_park_inside_a_closed_generic_initializer_and_publish_to_other_threads() {
    let Some(dll) = dotnet::build("cil-worker-generic-publish", r#"
using System;
using System.Threading;
using System.Runtime.CompilerServices;

class Program {
    public static readonly ManualResetEvent Started = new(false), Release = new(false);
    static readonly AutoResetEvent entering = new(false);
    [ThreadStatic] public static int Local;
    public static int Starts;
    static int owned, observed, interrupted;
    static object token;

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Read<T>() => State<T>.Value;
    [MethodImpl(MethodImplOptions.NoInlining)]
    static void Write<T>(object value) => State<T>.Saved = value;
    static void Owner() {
        Local = Environment.CurrentManagedThreadId;
        owned = Read<string>();
        if (Local != Environment.CurrentManagedThreadId) owned = -1;
    }
    static void Reader() {
        entering.Set();
        observed = Read<string>();
        try { Thread.Sleep(10); }
        catch (ThreadInterruptedException) { interrupted = 1; }
    }
    static void Writer() {
        token = new object();
        entering.Set();
        Write<string>(token);
    }
    static int Main() {
        Local = 99;
        var owner = new Thread(Owner) { IsBackground = true };
        var reader = new Thread(Reader) { IsBackground = true };
        var writer = new Thread(Writer) { IsBackground = true };
        owner.Start();
        if (!Started.WaitOne(5000)) return 1;
        reader.Start();
        if (!entering.WaitOne(5000) || reader.Join(5)) return 2;
        writer.Start();
        if (!entering.WaitOne(5000) || writer.Join(5)) return 3;
        reader.Interrupt();
        GC.Collect();
        if (Read<object>() != 12 || Local != 99 || owner.Join(5)) return 4;
        Release.Set();
        // The synchronous main thread must drive the queued owner too.
        if (Read<string>() != 31) return 5;
        if (!reader.Join(5000) || !writer.Join(5000) || !owner.Join(5000)) return 6;
        if (owned != 31 || observed != 31 || interrupted != 1 || Starts != 2) return 7;
        if (!ReferenceEquals(token, State<string>.Saved) || State<object>.Saved != null) return 8;
        return 0;
    }
}

static class State<T> {
    public static int Value;
    public static object Saved;
    static State() {
        Program.Starts++;
        if (typeof(T) == typeof(string)) {
            int id = Program.Local;
            Value = 7;
            Program.Started.Set();
            if (!Program.Release.WaitOne(5000)) throw new TimeoutException();
            GC.Collect();
            if (id == 0 || id != Program.Local || id != Environment.CurrentManagedThreadId) throw new Exception();
            Saved = null;
            Value = 31;
        } else {
            Value = 12;
        }
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn failed_worker_initializers_unwind_and_keep_the_same_failure_for_waiters_and_future_calls() {
    let Some(dll) = dotnet::build("cil-worker-class-failure", r#"
using System;
using System.Threading;
using System.Runtime.CompilerServices;
class Program {
    public static readonly ManualResetEvent Ready = new(false), Release = new(false), Entering = new(false);
    public static int Attempts, Finalized;
    static Exception owner, waiter;
    static void Owner() {
        try { GC.KeepAlive(Outer.Value); }
        catch (TypeInitializationException e) { owner = e.InnerException?.InnerException; }
    }
    static void Waiter() {
        Entering.Set();
        try { Broken.Warmed(); }
        catch (TypeInitializationException e) { waiter = e.InnerException; }
    }
    static int Main() {
        var a = new Thread(Owner) { IsBackground = true };
        var b = new Thread(Waiter) { IsBackground = true };
        a.Start();
        if (!Ready.WaitOne(5000)) return 1;
        b.Start();
        if (!Entering.WaitOne(5000) || b.Join(5)) return 2;
        Release.Set();
        if (!a.Join(5000) || !b.Join(5000)) return 3;
        if (!(owner is InvalidOperationException) || !ReferenceEquals(owner, waiter)) return 4;
        GC.Collect();
        try { Broken.Warmed(); return 5; }
        catch (TypeInitializationException e) {
            if (!ReferenceEquals(e.InnerException, owner)) return 6;
        }
        return Attempts == 1 && Finalized == 1 ? 0 : 7;
    }
}
static class Outer {
    public static readonly int Value;
    static Outer() { Value = Broken.Value; }
}
static class Broken {
    public static int Value;
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static void Warmed() { }
    static Broken() {
        Value = 7;
        Warmed();
        Program.Attempts++;
        try {
            Program.Ready.Set();
            if (!Program.Release.WaitOne(5000)) throw new TimeoutException();
            throw new InvalidOperationException();
        } finally { Program.Finalized++; }
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn a_cycle_of_initializer_owners_allows_only_the_cycle_closer_to_see_partial_statics() {
    let Some(dll) = dotnet::build("cil-worker-class-cycle", r#"
using System;
using System.Threading;
class Program {
    public static readonly ManualResetEvent LeftReady = new(false), RightReady = new(false);
    static int left, right;
    static void First() { left = Left.Value; }
    static void Second() { right = Right.Value; }
    static int Main() {
        var a = new Thread(First) { IsBackground = true };
        var b = new Thread(Second) { IsBackground = true };
        a.Start();
        if (!LeftReady.WaitOne(5000)) return 1;
        b.Start();
        if (!a.Join(5000) || !b.Join(5000)) return 2;
        if (left != Left.Value || right != Right.Value) return 3;
        return (left == 31 && right == 21) || (left == 12 && right == 32) ? 0 : 4;
    }
}
static class Left {
    public static int Value;
    static Left() {
        Value = 1;
        Program.LeftReady.Set();
        if (!Program.RightReady.WaitOne(5000)) throw new TimeoutException();
        Value = 10 + Right.Value;
    }
}
static class Right {
    public static int Value;
    static Right() {
        Value = 2;
        Program.RightReady.Set();
        if (!Program.LeftReady.WaitOne(5000)) throw new TimeoutException();
        Value = 20 + Left.Value;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    run(&dll);
}

#[test]
fn a_worker_exception_cannot_be_caught_around_join() {
    let Some(dll) = dotnet::build("cil-thread-unhandled", r#"
using System;
using System.Threading;
class Program {
    static void Fail() => throw new InvalidOperationException("worker escaped");
    static int Main() {
        try {
            var worker = new Thread(Fail);
            worker.Start();
            worker.Join();
            return 1;
        } catch (Exception) { return 2; }
    }
}
"#) else { return };
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(30));
        assert_eq!(run.code, 134, "{mode}: {} {}", run.stdout, run.stderr);
        assert!(run.stderr.contains("System.InvalidOperationException: worker escaped"), "{mode}: {}", run.stderr);
        assert!(run.stderr.contains("Program.Fail("), "{mode}: {}", run.stderr);
        assert!(!run.stderr.contains("Program.Main("), "{mode}: {}", run.stderr);
    }
}
