//! Lists that borrow their elements. Another list, which no program sees, has the counts of the elements of a long one,
//! and every copy of that is an owner of the list instead of one of each element. A copy then costs no more than its
//! memory. What the storage of compiled programs ([`crate::managed`]) and that of [`super::PackedVec`] decide alike is here.

/// How many owners elements can be borrowed from.
pub const OWNERS: usize = 8;
/// Elements that are worth to be borrowed.
pub const LEAST: usize = 64;
/// How many elements the owners of a list may keep for each one that it has.
pub const KEPT: usize = 4;
/// So often borrowed elements change before the next change counts them all.
pub const CHANGES: u8 = 7;

/// Whether `part` of `all` elements is worth to be borrowed, by its length.
#[inline]
pub const fn worth(part: usize, all: usize) -> bool {
    part >= LEAST && part >= all / KEPT
}

/// What there is for one more owner.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    /// It is one already.
    There,
    /// It can be this one.
    At(usize),
    Full,
}

/// Where among `owners` one goes that is the `same` as another, or into a `free` place.
#[inline]
pub fn place<T>(owners: &[T], same: impl Fn(&T) -> bool, free: impl Fn(&T) -> bool) -> Place {
    if owners.iter().any(same) {
        return Place::There;
    }
    owners.iter().position(free).map_or(Place::Full, Place::At)
}
