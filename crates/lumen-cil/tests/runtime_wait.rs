//! Integration coverage for monitors, managed timers and the cooperative scheduler.
#[path = "support/dotnet.rs"]
mod dotnet;

use std::time::Duration;

fn exercise(source: &str) {
    let Some(dll) = dotnet::build("cil-runtime-wait", source) else { return };
    for &mode in dotnet::ENTRY_MODES {
        let run = dotnet::run(&dll, Some(mode), Duration::from_secs(45));
        assert_eq!(run.code, 0, "{mode}: {} {}", run.stdout, run.stderr);
    }
}

#[test]
fn managed_lock_ownership_tracks_the_current_thread_and_restores_the_parent() {
    exercise(
        r#"
using System;
using System.Threading;
class Program {
    static int Check() {
        int id = Environment.CurrentManagedThreadId;
        var gate = new Lock();
        if (id <= 0 || id != Thread.CurrentThread.ManagedThreadId || gate.IsHeldByCurrentThread) return -1;
        using (gate.EnterScope()) {
            if (!gate.IsHeldByCurrentThread) return -2;
        }
        return gate.IsHeldByCurrentThread ? -3 : id;
    }
    static int Main() {
        int parent = Check(), child = 0;
        var thread = new Thread(() => child = Check());
        int expected = thread.ManagedThreadId;
        thread.Start();
        thread.Join();
        return parent > 0 && child > 0 && child == expected && child != parent && parent == Check() ? 0 : 1;
    }
}
"#,
    );
}

#[test]
fn task_wait_drives_delay_and_configured_value_task_continuations() {
    exercise(
        r#"
using System.Threading.Tasks;
class Program {
    static int completed;
    static async Task Work() {
        for (int i = 0; i < 4; i++) {
            var next = Task.Delay(1).ContinueWith(_ => "done");
            string value = await new ValueTask<string>(next).ConfigureAwait(false);
            if (value == "done") completed++;
        }
    }
    static int Main() {
        Task.Run(Work).Wait();
        return completed == 4 ? 0 : 1;
    }
}
"#,
    );
}

#[test]
fn waits_pump_rearmed_callbacks_and_respect_disabled_timers() {
    exercise(
        r#"
using System.Threading;
class Program {
    static int Main() {
        using var fired = new AutoResetEvent(false);
        int count = 0;
        using var timer = new Timer(_ => { count++; fired.Set(); }, null, 60000, Timeout.Infinite);
        if (fired.WaitOne(0)) return 1;
        timer.Change(1, Timeout.Infinite);
        if (!fired.WaitOne(10000) || count != 1) return 2;
        timer.Change(1, Timeout.Infinite);
        if (!fired.WaitOne(10000) || count != 2) return 3;
        timer.Change(60000, Timeout.Infinite);
        timer.Change(Timeout.Infinite, Timeout.Infinite);
        if (fired.WaitOne(2) || count != 2) return 4;
        return 0;
    }
}
"#,
    );
}

#[test]
fn monitors_follow_the_object_across_collection_and_waiting_threads() {
    exercise(
        r#"
using System;
using System.Runtime.CompilerServices;
using System.Threading;
class Program {
    [MethodImpl(MethodImplOptions.NoInlining)]
    static WeakReference Transient() {
        var key = new object();
        lock (key) Monitor.PulseAll(key);
        return new WeakReference(key);
    }
    static int Main() {
        object gate = new object();
        bool pulse = false;
        int child = 0;
        try { Monitor.Enter(null!); return 1; } catch (ArgumentNullException) {}
        try { Monitor.Exit(gate); return 2; } catch (SynchronizationLockException) {}
        if (Monitor.IsEntered(gate)) return 3;
        lock (gate) {
            Monitor.Enter(gate);
            GC.Collect();
            if (!Monitor.IsEntered(gate)) return 4;
            var t = new Thread(() => {
                if (Monitor.TryEnter(gate, 5)) {
                    Monitor.Exit(gate);
                    child = 1;
                } else child = 2;
            });
            t.Start();
            t.Join();
            if (child != 2) return 5;
            var worker = new Thread(() => {
                lock (gate) { pulse = true; Monitor.Pulse(gate); }
            });
            worker.Start();
            if (!Monitor.Wait(gate, 2000) || !Monitor.IsEntered(gate) || !pulse) return 6;
            worker.Join();
            Monitor.Exit(gate);
            if (!Monitor.IsEntered(gate)) return 7;
        }
        if (Monitor.IsEntered(gate)) return 8;
        var weak = Transient();
        GC.Collect();
        return weak.IsAlive ? 9 : 0;
    }
}
"#,
    );
}

#[test]
fn synchronized_methods_share_monitors_and_release_them_on_return_and_throw() {
    exercise(
        r#"
using System;
using System.Runtime.CompilerServices;
using System.Threading;
struct Pair { public object Obj; public int Num; }
class Box { public int Num; }
class Program {
    WeakReference? lost;

    [MethodImpl(MethodImplOptions.Synchronized)]
    static bool Held() => Monitor.IsEntered(typeof(Program));

    [MethodImpl(MethodImplOptions.Synchronized)]
    Pair Read(int depth) {
        if (!Monitor.IsEntered(this)) throw new Exception("unlocked");
        GC.Collect();
        if (depth == 0) return new Pair { Obj = new Box { Num = 371 }, Num = 88 };
        return Read(depth - 1);
    }

    [MethodImpl(MethodImplOptions.Synchronized)]
    ref int Address() => ref new Box { Num = 23 }.Num;

    [MethodImpl(MethodImplOptions.Synchronized)]
    public void Fail() => throw new ArgumentException();

    [MethodImpl(MethodImplOptions.Synchronized | MethodImplOptions.NoInlining)]
    Pair DropLock() {
        var target = new Box();
        lost = new WeakReference(target);
        Monitor.Exit(this);
        // The implicit Exit fails. The struct will never reach its caller.
        return new Pair { Obj = target };
    }

    static int Main() {
        var p = new Program();
        if (!Held() || Monitor.IsEntered(typeof(Program))) return 1;
        var f = new Func<int, Pair>(p.Read);
        var pair = f(3);
        if (Monitor.IsEntered(p) || pair.Num != 88 || ((Box)pair.Obj).Num != 371) return 2;
        ref int n = ref p.Address();
        GC.Collect();
        if (n != 23) return 3;
        try { p.Fail(); return 4; } catch (ArgumentException) {}
        if (Monitor.IsEntered(p)) return 5;
        lock (p) {
            try { p.Fail(); return 6; } catch (ArgumentException) {}
            if (!Monitor.IsEntered(p)) return 7;
        }
        if (Monitor.IsEntered(p)) return 8;
        try { typeof(Program).GetMethod(nameof(Fail))!.Invoke(p, null); return 9; }
        catch (System.Reflection.TargetInvocationException e) {
            if (e.InnerException is not ArgumentException || Monitor.IsEntered(p)) return 10;
        }
        try { p.DropLock(); return 11; } catch (SynchronizationLockException) {}
        GC.Collect();
        return p.lost!.IsAlive ? 12 : 0;
    }
}
"#,
    );
}

#[test]
fn a_contending_monitor_can_park_while_the_parent_still_holds_the_lock() {
    exercise(
        r#"
using System;
using System.Threading;
namespace System.Threading {
    // A user type with a matching metadata name and signature is ordinary IL.
    static class ObjectHeader {
        internal static bool IsAcquired(object key) => false;
    }
}
class Program {
    static int Check(bool timed) {
        var gate = new object();
        using var started = new ManualResetEvent(false);
        int seen = 0;
        var child = new Thread(() => {
            started.Set();
            if (timed) {
                if (!Monitor.TryEnter(gate, 10000)) { seen = -1; return; }
            } else {
                Monitor.Enter(gate);
            }
            try {
                lock (gate) {
                    GC.Collect();
                    seen = Monitor.IsEntered(gate) ? 1 : -2;
                }
                if (!Monitor.IsEntered(gate)) seen = -3;
            } finally { Monitor.Exit(gate); }
            if (Monitor.IsEntered(gate)) seen = -4;
        });
        lock (gate) {
            child.Start();
            if (!started.WaitOne(5000)) return 1;
            // Give the child a turn in Enter while this thread owns gate.
            if (child.Join(10)) return 2;
            GC.Collect();
            if (!Monitor.IsEntered(gate) || ObjectHeader.IsAcquired(gate) || seen != 0) return 3;
        }
        if (!child.Join(5000) || seen != 1) return 4;
        if (!Monitor.TryEnter(gate)) return 5;
        Monitor.Exit(gate);
        return 0;
    }
    static int Main() {
        int r = Check(false);
        return r == 0 ? Check(true) : r + 10;
    }
}
"#,
    );
}

#[test]
fn synchronized_calls_preserve_arguments_returns_and_unwind_across_suspension() {
    exercise(
        r#"
using System;
using System.Runtime.CompilerServices;
using System.Threading;
class Box { public int Value; }
struct Pair { public Box Box; public int Offset; }
class Gate {
    public readonly ManualResetEvent Started = new(false);
    public readonly ManualResetEvent Entered = new(false);
    public readonly ManualResetEvent Continue = new(false);
    public int Result;

    [MethodImpl(MethodImplOptions.Synchronized)]
    Pair Update(Pair p, ref int number) {
        Entered.Set();
        if (!Continue.WaitOne(10000)) throw new TimeoutException();
        GC.Collect();
        if (!Monitor.IsEntered(this)) throw new Exception("lost lock");
        number += p.Offset;
        p.Box.Value += number;
        return new Pair { Box = new Box { Value = p.Box.Value }, Offset = number };
    }

    [MethodImpl(MethodImplOptions.Synchronized)]
    ref int Address() {
        Thread.Sleep(1);
        return ref new Box { Value = 81 }.Value;
    }

    [MethodImpl(MethodImplOptions.Synchronized)]
    void Fail() {
        Thread.Sleep(1);
        GC.Collect();
        throw new ArgumentException();
    }

    public void Work() {
        int value = 5;
        Started.Set();
        Pair answer = Update(new Pair { Box = new Box { Value = 31 }, Offset = 6 }, ref value);
        GC.Collect();
        if (Monitor.IsEntered(this) || answer.Box.Value != 42 || answer.Offset != 11 || value != 11) return;
        ref int n = ref Address();
        GC.Collect();
        if (Monitor.IsEntered(this) || n != 81) return;
        try { Fail(); }
        catch (ArgumentException) when (Monitor.IsEntered(this)) {
            // First-pass filters run while the monitor is owned. The
            // synchronized finally must exit before the catch body.
            if (!Monitor.IsEntered(this)) Result = 1;
        }
    }
}
class Program {
    static int Main() {
        var gate = new Gate();
        var child = new Thread(gate.Work);
        lock (gate) {
            child.Start();
            if (!gate.Started.WaitOne(5000) || child.Join(10)) return 1;
            GC.Collect();
            if (gate.Entered.WaitOne(0)) return 2;
        }
        if (!gate.Entered.WaitOne(5000)) return 3;
        GC.Collect();
        if (Monitor.TryEnter(gate)) { Monitor.Exit(gate); return 4; }
        gate.Continue.Set();
        if (!child.Join(5000) || gate.Result != 1) return 5;
        if (!Monitor.TryEnter(gate)) return 6;
        Monitor.Exit(gate);
        return 0;
    }
}
"#,
    );
}
