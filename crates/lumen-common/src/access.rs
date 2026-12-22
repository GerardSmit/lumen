//! What a runtime lets its scripts reach outside the language: a set of [`Caps`]. A native
//! names the ones it needs in its declaration (`needs(..)` in `lumen-bind`), and every call is
//! checked against the set of the runtime it runs in. `docs/security.md` is the guide.

use core::ops::BitOr;

/// A set of capabilities. Files are not one of them: a script's paths and descriptors go
/// through the file system its runtime was given, whatever this set holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Caps(u8);

impl Caps {
    pub const NONE: Caps = Caps(0);
    /// Start other programs, signal or wait for processes, fork or replace this one.
    pub const PROCESS: Caps = Caps(1);
    /// Load shared libraries and call machine code.
    pub const NATIVE: Caps = Caps(2);
    /// Open or accept connections and look up names.
    pub const NET: Caps = Caps(4);
    /// Reach the disk or raw descriptors around the runtime's file system.
    pub const DISK: Caps = Caps(8);
    /// Read or change the host process and machine: environment, user, limits, terminal.
    pub const SYSTEM: Caps = Caps(16);
    pub const ALL: Caps = Caps(31);

    /// Every capability with the name declarations and command lines use for it.
    pub const NAMED: [(&'static str, Caps); 5] = [
        ("process", Caps::PROCESS),
        ("native", Caps::NATIVE),
        ("net", Caps::NET),
        ("disk", Caps::DISK),
        ("system", Caps::SYSTEM),
    ];

    pub fn named(name: &str) -> Option<Caps> {
        Caps::NAMED
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, c)| *c)
    }

    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Caps::NAMED
            .iter()
            .filter(move |(_, c)| self.contains(*c))
            .map(|(n, _)| *n)
    }

    /// Whether every capability of `other` is in this set.
    #[inline]
    pub const fn contains(self, other: Caps) -> bool {
        self.0 & other.0 == other.0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn with(self, other: Caps) -> Caps {
        Caps(self.0 | other.0)
    }

    pub const fn without(self, other: Caps) -> Caps {
        Caps(self.0 & !other.0)
    }
}

impl BitOr for Caps {
    type Output = Caps;
    fn bitor(self, other: Caps) -> Caps {
        self.with(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets() {
        let c = Caps::PROCESS | Caps::NET;
        assert!(c.contains(Caps::NET) && c.contains(Caps::NONE));
        assert!(!c.contains(Caps::NET | Caps::DISK));
        assert_eq!(c.without(Caps::NET), Caps::PROCESS);
        assert!(c.names().eq(["process", "net"]));
        assert_eq!(Caps::named("disk"), Some(Caps::DISK));
        assert_eq!(Caps::named("files"), None);
        assert_eq!(
            Caps::NAMED.iter().fold(Caps::NONE, |a, (_, c)| a | *c),
            Caps::ALL
        );
    }
}
