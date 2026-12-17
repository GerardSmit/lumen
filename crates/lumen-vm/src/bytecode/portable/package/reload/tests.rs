use super::super::{encode, Body, Identity, Signature, Source, NUMERIC};
use super::*;
use crate::bytecode::{
    insn::{abc, ad},
    Op,
};

const ID: Identity = Identity {
    module: 93,
    adapter: 4,
    adapter_version: 1,
    layout: 6,
    fields: 1,
};
const KEY: Key = Key {
    module: ID.module,
    function: 9,
};
const KEY2: Key = Key {
    module: ID.module,
    function: 23,
};
const SIG: Signature = Signature {
    arguments: 1,
    captures: 1,
    frame: 4,
    kind: Kind::Function,
};
const RET: u32 = abc(Op::Return as u8, 0, 2, 0);
const CODE: &[u32] = &[
    abc(Op::Add as u8, 0, 0, 1),
    abc(Op::Add as u8, 0, 0, 2),
    ad(Op::LoadK as u8, 3, 0),
    abc(Op::Add as u8, 0, 0, 3),
    RET,
];
const INPUTS: Inputs<'static> = Inputs {
    arguments: &[10.0],
    captures: &[3.0],
    state: &[2.0],
};

fn policy() -> Policy<'static> {
    Policy {
        identity: ID,
        dependencies: &[],
        entries: 3,
        services: NUMERIC,
        limits: Limits {
            registers: 6,
            words: 32,
            constants: 3,
        },
        staging: 1024,
    }
}

fn allowance() -> Budget {
    Budget {
        bytes: 4096,
        retired: 2,
        owners: 6,
    }
}

fn body(function: u32, version: u32) -> Body<'static> {
    Body {
        function,
        version,
        signature: SIG,
        code: CODE,
    }
}

fn version(generation: u32, identity: Identity, bodies: &[Body<'_>]) -> Vec<u8> {
    encode(Source {
        identity,
        generation,
        dependencies: &[],
        bodies,
        constants: &[generation as f64],
    })
    .unwrap()
}

fn package(n: u32) -> Vec<u8> {
    version(n, ID, &[body(KEY.function, n), body(KEY2.function, n)])
}

fn slot() -> Slot {
    Slot::install(&package(1), policy(), allowance()).unwrap()
}

fn call(slot: &Slot, key: Key) -> f64 {
    slot.call(key, INPUTS, &mut [0.0; 6]).unwrap()
}

#[test]
fn repeated_publication_preserves_state_and_reclaims_every_old_version() {
    let slot = slot();
    let baseline = slot.usage().resident();
    let mut state = 0.0;
    for n in 2..=130 {
        let saved = slot.bind(KEY, &[3.0]).unwrap();
        let bytes = package(n);
        let pending = slot.stage(&bytes).unwrap();
        drop(bytes);
        assert_eq!(call(&slot, KEY), 14.0 + n as f64);
        assert_eq!(call(&slot, KEY2), 14.0 + n as f64);
        assert!(slot.usage().staged > 0);
        assert_eq!(slot.stage(&package(n + 1)).err(), Some(Error::Busy));
        assert_eq!(pending.publish_at_safe_point(), Ok(n));
        assert_eq!(saved.generation(), n - 1);
        assert_eq!(
            saved.call(&[10.0], &[2.0], &mut [0.0; 4]),
            Ok(14.0 + n as f64)
        );
        assert_eq!(slot.usage().retired_count, 1);
        assert_eq!(call(&slot, KEY), 15.0 + n as f64);
        assert_eq!(call(&slot, KEY2), 15.0 + n as f64);
        state = slot
            .call(
                KEY,
                Inputs {
                    state: &[state],
                    ..INPUTS
                },
                &mut [0.0; 4],
            )
            .unwrap();
        drop(saved);
        assert_eq!(slot.usage().resident(), baseline);
    }
    assert_eq!(state, (2..=130).map(|n| 13.0 + n as f64).sum::<f64>());
    assert_eq!(slot.usage().owners, 0);
}

#[test]
fn rejection_leaves_every_live_binding_usable() {
    let slot = slot();
    let existing = slot.bind(KEY2, &[3.0]).unwrap();
    let baseline = slot.usage().resident();
    let updated = body(9, 2);
    let incompatible = |sig| {
        version(
            2,
            ID,
            &[
                updated,
                Body {
                    signature: sig,
                    ..body(23, 2)
                },
            ],
        )
    };
    let valid = package(2);
    let mut damaged = valid.clone();
    *damaged.last_mut().unwrap() ^= 1;
    for (bytes, error) in [
        (damaged, Error::Integrity),
        (package(1), Error::Stale),
        (version(2, ID, &[updated, body(23, 1)]), Error::Stale),
        (version(2, ID, &[updated]), Error::Incompatible),
        (version(2, ID, &[updated, body(24, 2)]), Error::Incompatible),
        (
            version(2, Identity { layout: 7, ..ID }, &[updated, body(23, 2)]),
            Error::Incompatible,
        ),
        (
            incompatible(Signature { frame: 5, ..SIG }),
            Error::Incompatible,
        ),
        (
            incompatible(Signature {
                arguments: 0,
                captures: 2,
                ..SIG
            }),
            Error::Incompatible,
        ),
    ] {
        assert_eq!(slot.stage(&bytes).err(), Some(error));
        assert_eq!(slot.generation(), 1);
        assert_eq!(slot.usage().resident(), baseline);
        assert_eq!(call(&slot, KEY), 16.0);
        assert_eq!(existing.call(&[10.0], &[2.0], &mut [0.0; 4]), Ok(16.0));
    }
    let outer = slot.native_borrow().unwrap();
    let inner = slot.native_borrow().unwrap();
    let pending = slot.stage(&valid).unwrap();
    drop(inner);
    assert_eq!(pending.publish_at_safe_point(), Err(Error::Busy));
    assert_eq!(slot.usage().resident(), baseline);
    assert_eq!(call(&slot, KEY), 16.0);
    drop(outer);
    drop(slot.stage(&valid).unwrap());
    assert_eq!(slot.generation(), 1);
    assert_eq!(slot.usage().resident(), baseline);
    assert_eq!(slot.stage(&valid).unwrap().publish_at_safe_point(), Ok(2));
}

#[test]
fn exact_overlap_allowance_and_last_owner_retirement() {
    let old = package(1);
    let new = package(2);
    let current = slot().usage().resident();
    let overlap = Module::cost(&new, policy()).unwrap().staging().unwrap();
    let limits = Budget {
        bytes: current + overlap + 8,
        ..allowance()
    };
    let slot = Slot::install(&old, policy(), limits).unwrap();
    let alias = slot.bind(KEY, &[3.0]).unwrap();
    let second = slot.bind(KEY, &[3.0]).unwrap();
    assert_eq!(slot.stage(&new).err(), Some(Error::Budget));
    assert_eq!(call(&slot, KEY), 16.0);
    drop(second);
    slot.stage(&new).unwrap().publish_at_safe_point().unwrap();
    assert_eq!(slot.usage().peak, limits.bytes);
    assert_eq!(slot.stage(&package(3)).err(), Some(Error::Budget));
    assert_eq!(call(&slot, KEY2), 17.0);
    drop(alias);
    assert_eq!(slot.usage().retired, 0);
    slot.stage(&package(3))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    assert_eq!(slot.usage().resident(), current);
    assert_eq!(call(&slot, KEY), 18.0);
}

#[test]
fn retirement_table_can_fill_after_staging() {
    let slot = Slot::install(
        &package(1),
        policy(),
        Budget {
            retired: 1,
            owners: 2,
            ..allowance()
        },
    )
    .unwrap();
    let first = slot.bind(KEY, &[3.0]).unwrap();
    slot.stage(&package(2))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    let next = slot.stage(&package(3)).unwrap();
    let second = slot.bind(KEY, &[3.0]).unwrap();
    assert_eq!(slot.bind(KEY, &[0.0]).err(), Some(Error::Budget));
    assert_eq!(next.publish_at_safe_point(), Err(Error::Budget));
    assert_eq!(slot.usage().staged, 0);
    assert_eq!(call(&slot, KEY), 17.0);
    drop(first);
    slot.stage(&package(3))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    assert_eq!(call(&slot, KEY), 18.0);
    assert_eq!(second.call(&[10.0], &[2.0], &mut [0.0; 4]), Ok(17.0));
    drop(second);
    assert_eq!(slot.usage().retired_count, 0);
}

#[cfg(feature = "portable-generator")]
#[test]
fn parked_call_and_closure_keep_original_code_until_both_finish() {
    use super::super::GENERATOR;
    use crate::exec::{Resume, Suspend};
    const YIELDS: &[u32] = &[
        abc(Op::Add as u8, 0, 0, 1),
        abc(Op::Yield as u8, 0, 2, 2),
        abc(Op::Add as u8, 0, 0, 2),
        ad(Op::LoadK as u8, 3, 0),
        abc(Op::Add as u8, 0, 0, 3),
        RET,
    ];
    let gen = |n, frame| {
        version(
            n,
            ID,
            &[
                body(9, n),
                Body {
                    signature: Signature {
                        kind: Kind::Generator,
                        frame,
                        ..SIG
                    },
                    code: YIELDS,
                    ..body(23, n)
                },
            ],
        )
    };
    let first = gen(1, 4);
    assert_eq!(
        Module::load(&first, policy()).err(),
        Some(Error::Capability(GENERATOR))
    );
    let policy = Policy {
        services: NUMERIC | GENERATOR,
        ..policy()
    };
    let slot = Slot::install(&first, policy, allowance()).unwrap();
    let baseline = slot.usage().resident();
    assert_eq!(slot.call(KEY2, INPUTS, &mut [0.0; 4]), Err(Error::Entry));
    assert_eq!(slot.generator(KEY, INPUTS).err(), Some(Error::Entry));
    assert_eq!(
        slot.generator(KEY2, Inputs::default()).err(),
        Some(Error::Arguments)
    );
    assert_eq!(slot.usage().owners, 0);
    let saved = slot.bind(KEY, &[3.0]).unwrap();
    let mut parked = slot.generator(KEY2, INPUTS).unwrap();
    assert!(matches!(
        parked.resume(Resume::Next(0.0)),
        Ok(Suspend::Yield(13.0))
    ));
    assert_eq!(slot.stage(&gen(2, 5)).err(), Some(Error::Incompatible));
    slot.stage(&gen(2, 4))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    assert_eq!(call(&slot, KEY), 17.0);
    assert_eq!(slot.usage().retired_count, 1);
    assert_eq!(slot.usage().pinned_values, 40);
    drop(saved);
    assert_eq!(slot.usage().retired_count, 1);
    assert!(matches!(
        parked.resume(Resume::Next(30.0)),
        Ok(Suspend::Done(33.0))
    ));
    assert!(parked.done());
    assert_eq!(slot.usage().resident(), baseline);
    let mut fresh = slot.generator(KEY2, INPUTS).unwrap();
    assert!(matches!(
        fresh.resume(Resume::Next(0.0)),
        Ok(Suspend::Yield(13.0))
    ));
    assert!(matches!(
        fresh.resume(Resume::Next(30.0)),
        Ok(Suspend::Done(34.0))
    ));
    let mut abandoned = slot.generator(KEY2, INPUTS).unwrap();
    assert!(matches!(
        abandoned.resume(Resume::Next(0.0)),
        Ok(Suspend::Yield(_))
    ));
    slot.stage(&gen(3, 4))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    drop(abandoned);
    assert_eq!(slot.usage().resident(), baseline);
}

#[test]
fn independent_pins_retire_the_middle_generation_first() {
    let slot = slot();
    let baseline = slot.usage();
    let first = slot.bind(KEY, &[3.0]).unwrap();
    slot.stage(&package(2))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    let middle = slot.bind(KEY, &[4.0]).unwrap();
    slot.stage(&package(3))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    // An unpinned current version can be discarded even if all rows are full.
    slot.stage(&package(4))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    assert_eq!(slot.usage().retired, baseline.live * 2);
    assert_eq!(middle.call(&[10.0], &[2.0], &mut [0.0; 4]), Ok(18.0));
    drop(middle);
    assert_eq!(slot.usage().retired, baseline.live);
    assert_eq!(first.call(&[10.0], &[2.0], &mut [0.0; 4]), Ok(16.0));
    let last = slot.bind(KEY2, &[5.0]).unwrap();
    slot.stage(&package(5))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    // Dropping the oldest pin moves another pinned row into its former slot.
    drop(first);
    assert_eq!(last.call(&[10.0], &[2.0], &mut [0.0; 4]), Ok(21.0));
    drop(last);
    assert_eq!(call(&slot, KEY), 20.0);
    assert_eq!(slot.usage().resident(), baseline.resident());
}

#[test]
fn invalid_unused_body_and_dependency_do_not_block_the_next_update() {
    use super::super::{encode::serialize, Dependency};
    let slot = slot();
    let invalid = Body {
        code: &[abc(Op::Return as u8, 7, 2, 0)],
        ..body(23, 2)
    };
    let src = Source {
        identity: ID,
        generation: 2,
        dependencies: &[],
        bodies: &[body(9, 2), invalid],
        constants: &[2.0],
    };
    let bytes = serialize(src).unwrap();
    let before = slot.usage().resident();
    assert!(matches!(slot.stage(&bytes), Err(Error::Bytecode(_))));
    assert_eq!(slot.usage().resident(), before);
    assert_eq!(call(&slot, KEY2), 16.0);
    let incompatible = encode(Source {
        dependencies: &[Dependency {
            module: 12,
            interface: 55,
        }],
        bodies: &[body(9, 2), body(23, 2)],
        ..src
    })
    .unwrap();
    assert_eq!(slot.stage(&incompatible).err(), Some(Error::Dependency));
    assert_eq!(slot.usage().resident(), before);
    assert_eq!(call(&slot, KEY), 16.0);
    slot.stage(&package(2))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    assert_eq!(call(&slot, KEY2), 17.0);
}

#[test]
fn no_retirement_storage_is_needed_when_pinning_is_disabled() {
    let zero = Budget {
        retired: 0,
        owners: 0,
        ..allowance()
    };
    let slot = Slot::install(&package(1), policy(), zero).unwrap();
    assert_eq!(slot.usage().table, 0);
    assert_eq!(slot.bind(KEY, &[0.0]).err(), Some(Error::Budget));
    slot.stage(&package(2))
        .unwrap()
        .publish_at_safe_point()
        .unwrap();
    assert_eq!(call(&slot, KEY2), 17.0);
    let huge = Budget {
        retired: usize::MAX,
        ..zero
    };
    assert_eq!(huge.table_bytes(), Err(Error::Budget));
    let small = Budget {
        bytes: Module::cost(&package(1), policy())
            .unwrap()
            .staging()
            .unwrap()
            - 1,
        ..zero
    };
    assert_eq!(
        Slot::install(&package(1), policy(), small).err(),
        Some(Error::Budget)
    );
}
