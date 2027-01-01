//! Engine-neutral OS services: `errno` maps OS errors to libuv names and numeric errnos, `fs`
//! holds the file-system primitives both the Node and the Python runtimes are built on, `channel` the
//! thread-safe message queue behind JS message ports and Python interpreter channels, plus
//! executable memory mappings shared by language runtimes and code generators.

#[cfg(feature = "vfs")]
pub mod access;
#[cfg(target_os = "android")]
mod bionic;
#[cfg(feature = "channel")]
pub mod channel;
#[cfg(feature = "child")]
pub mod child;
#[cfg(feature = "consts")]
pub mod consts;
pub mod dynlib;
#[cfg(feature = "embedded")]
pub mod embedded;
pub mod errno;
pub mod event;
#[cfg(feature = "fault")]
pub mod fault;
pub mod fdctl;
#[cfg(feature = "fonts")]
pub mod fonts;
pub mod fs;
#[cfg(feature = "image-file")]
pub mod image;
#[cfg(feature = "http")]
pub mod http_body;
#[cfg(feature = "ident")]
pub mod ident;
#[cfg(feature = "ipc")]
pub mod ipc;
#[cfg(feature = "jitmem")]
pub mod jitmem;
pub mod mmap;
#[cfg(feature = "native")]
pub mod native;
#[cfg(all(feature = "native-heap", any(windows, unix)))]
pub mod native_heap;
#[cfg(feature = "net")]
pub mod net;
pub mod parallel;
#[cfg(windows)]
mod pipe;
pub mod poll;
pub mod posix;
pub mod proc;
pub mod reactor;
pub mod rlimit;
pub mod sched;
pub mod signal;
#[cfg(feature = "spawn")]
pub mod spawn;
pub mod sysinfo;
#[cfg(feature = "syslog")]
pub mod syslog;
pub mod thread;
pub mod time;
pub mod tty;
#[cfg(feature = "uv")]
pub mod uv;
#[cfg(feature = "vfs")]
pub mod vfs;

pub use errno::FsError;
