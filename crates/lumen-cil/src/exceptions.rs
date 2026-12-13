//! Exception handling (P1-3): `try` / `catch` / `filter` / `finally` / `fault` regions on the
//! shared unwind (`lumen_vm::exec::unwind`, `PushHandler` / `PopHandler`), `throw`, `rethrow`,
//! `leave` through finalisers, stack traces, and the runtime-raised exceptions (`RtExc` in
//! `runtime.rs` becomes real `System.*Exception` instances). Extension-op range: 192..=207.
//!
//! P0 hook: `translate` refuses a body with exception clauses; `Runtime::exc` builds the thrown
//! value of runtime-raised errors and is the one place to change.
