//! Host identities at the type level ([`crate::Host::Tag`]): `only(..)` / `skip(..)` on an op or
//! member remove it from the expansion for the other hosts, so its trait bounds (a host's own
//! value or context types) are never required there. A host lumen-bind does not know by name
//! uses [`Other`]: it sees the items without `only(..)`.

/// The JS engine (`lumen`, host name `"js"`).
pub struct Js;

impl Js {
    /// Largest positive integer in the JavaScript Number safe range.
    pub const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

    /// Convert a native integer result to a JavaScript Number. An explicit
    /// BigInt result uses the host's separate BigInt conversion.
    #[inline]
    pub fn int_result(n: i128) -> Result<f64, alloc::string::String> {
        if n.unsigned_abs() <= u128::from(Self::MAX_SAFE_INTEGER) {
            Ok(n as i64 as f64)
        } else {
            Err(alloc::format!("result {n} exceeds Number.MAX_SAFE_INTEGER (return a BigInt)"))
        }
    }
}

/// The Python engine (`lumen-py`, host name `"py"`).
pub struct Py;
/// The Luau engine (`lumen-luau`, host name `"luau"`).
pub struct Luau;
/// The statically typed Pascal host (host name `"pascal"`).
pub struct Pascal;
/// Any other host.
pub struct Other;
