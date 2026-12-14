//! TLS transport for the runtime's `https`, `tls`, `fetch` and WebSocket clients.
//!
//! Desktop Unix loads system OpenSSL at runtime (see `openssl`). Android and Windows use rustls
//! on the ring provider, trusting the operating system's certificate store (see `rustls`). Both
//! backends expose the same [`TlsStream`] surface. The transport-free [`engine`] behind `node:tls`
//! loads OpenSSL at runtime on desktop Unix and on Windows.

#[cfg(all(unix, not(target_os = "android")))]
mod openssl;
#[cfg(all(unix, not(target_os = "android")))]
pub use openssl::TlsStream;
#[cfg(any(all(unix, not(target_os = "android")), windows))]
pub mod engine;

mod rustls;
pub use rustls::{
    client_config_with_roots, install_runtime_crypto, install_trust_anchors, ClientSession,
    PlaintextRead,
    RuntimeRandomFill, RuntimeUnixTimeSource,
};
#[cfg(any(not(unix), target_os = "android"))]
pub use rustls::TlsStream;
