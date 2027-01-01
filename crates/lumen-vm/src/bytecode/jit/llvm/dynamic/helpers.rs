//! The ids of the private helpers of a module. A helper that comes in variants has an id for each of them, and every
//! one starts behind the last id of the one before it.
use crate::aot_abi::dynamic as abi;

const FIRST: u32 = (1 << 27) + 0x50_0000;
/// The first id that something else has.
const LIMIT: u32 = FIRST + 0x10_0000;

const fn services() -> u32 {
    let (all, mut end, mut i) = (abi::Service::ALL, 0, 0);
    while i < all.len() {
        if all[i] as u32 >= end { end = all[i] as u32 + 1; }
        i += 1;
    }
    end
}

macro_rules! ids {
    ($next:expr;) => { const _: () = assert!($next <= LIMIT); };
    ($id:expr; $(#[$doc:meta])* $name:ident: $variants:expr, $($rest:tt)*) => {
        $(#[$doc])*
        pub(super) const $name: u32 = $id;
        ids! { $name + $variants; $($rest)* }
    };
}

ids! { FIRST;
    LOADER: 1,
    COPY_WORD: 1,
    COPY_EMPTY: 1,
    CLEAR_WORDS: 1,
    REPLACE_WORD: 1,
    WRITE_NAMED: 1,
    /// For the kinds of access.
    PACKED: 4,
    FIND_FIELD: 1,
    PUT_FIELD: 1,
    /// For getters and setters.
    ACCESSOR: 2,
    /// For the ways to add a field.
    ADD_FIELD: 8,
    COPY_FIELDS: 1,
    /// The second one takes the slots of the object alone.
    LOCATE: 2,
    HAS_FIELD: 1,
    INSTANCE_OF: 1,
    /// The second one asks for the prototype.
    INSTANCE: 2,
    INITIALIZER: 2,
    /// For the numbers of captures.
    CLOSURE: abi::CLOSURE_CAPTURES + 1,
    /// For the numbers of values.
    RECORD: abi::SHORT_LIST + 1,
    /// For the numbers of elements, and then for those that are taken out of the registers.
    LISTS: 2 * (abi::SHORT_LIST + 1),
    /// For the numbers of fields that an object with a prototype gets.
    INSTANCES: abi::SHORT_LIST + 1,
    /// For the kinds of literals.
    EMPTY: 3,
    READ_UNIT: 1,
    /// The second one asks the runtime for what a container does not have.
    READ_ELEMENT: 2,
    WALK: 1,
    ORDER: 1,
    /// For the numbers of operands, and then for those that may be numbers.
    JOIN: 2 * (super::body::joined::MOST as u32 + 1),
    FIND_ENTRY: 1,
    NEAR_ENTRY: 1,
    RELEASE: 1,
    BURY: 1,
    RELEASE_ANY: 1,
    CACHED_FIELD: 1,
    VACATE: 1,
    TRUTH: 16,
    COMPARE_NUMBERS: 6,
    EQUAL_TEXT: 1,
    /// For the services.
    REQUEST: services(),
}
