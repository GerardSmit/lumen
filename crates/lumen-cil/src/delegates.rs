//! Delegates and function pointers (P1-5): `ldftn` / `ldvirtftn`, delegate construction and
//! invoke, multicast, events, closures over Roslyn display classes. Extension-op range:
//! 224..=239 (shared with `async_rt`).
//!
//! P0 hook: method values (`Runtime::method_value`) are the callable `ldftn` pushes.
