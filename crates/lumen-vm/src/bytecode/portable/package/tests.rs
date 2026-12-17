use super::*;
use crate::bytecode::{
    insn::{abc, ad},
    Op, EXT_BASE,
};

const ID: Identity = Identity {
    module: 74,
    adapter: 9,
    adapter_version: 2,
    layout: 17,
    fields: 1,
};
const KEY: Key = Key {
    module: ID.module,
    function: 6,
};
const DEPS: &[Dependency] = &[Dependency {
    module: 91,
    interface: 17,
}];
const RETURN: u32 = abc(Op::Return as u8, 0, 2, 0);

fn policy() -> Policy<'static> {
    Policy {
        identity: ID,
        dependencies: DEPS,
        services: NUMERIC,
        entries: 2,
        staging: 1024,
        limits: Limits {
            registers: 4,
            constants: 1,
            words: 7,
        },
    }
}

fn source() -> Source<'static> {
    const MIX: &[u32] = &[
        abc(Op::Add as u8, 0, 0, 1),
        abc(Op::Add as u8, 0, 0, 2),
        ad(Op::LoadK as u8, 3, 0),
        abc(Op::Mul as u8, 0, 0, 3),
        RETURN,
    ];
    const BODIES: &[Body<'static>] = &[
        Body {
            function: 6,
            version: 3,
            signature: Signature {
                arguments: 1,
                captures: 1,
                frame: 4,
                kind: Kind::Function,
            },
            code: MIX,
        },
        Body {
            function: 7,
            version: 1,
            signature: Signature {
                arguments: 0,
                captures: 0,
                frame: 1,
                kind: Kind::Function,
            },
            code: &[RETURN],
        },
    ];
    Source {
        identity: ID,
        generation: 4,
        dependencies: DEPS,
        bodies: BODIES,
        constants: &[2.0],
    }
}

#[test]
fn owns_all_payloads_and_dispatches_by_stable_key() {
    let source = source();
    let mut unaligned = alloc::vec![0];
    unaligned.extend(encode(source).unwrap());
    assert_eq!(unaligned[1..], encode(source).unwrap());
    let module = Module::load(&unaligned[1..], policy()).unwrap();
    unaligned.fill(0);
    drop(unaligned);
    assert_eq!(module.identity(), ID);
    assert_eq!(module.generation(), 4);
    assert_eq!(module.services(), NUMERIC);
    assert_eq!(module.describe(KEY), Ok((3, source.bodies[0].signature)));
    let inputs = Inputs {
        arguments: &[9.0],
        captures: &[4.0],
        state: &[8.0],
    };
    let mut regs = [f64::NAN; 4];
    assert_eq!(module.call(KEY, inputs, &mut regs), Ok(42.0));
    let state = Inputs {
        state: &[-0.0],
        ..Inputs::default()
    };
    let val = module
        .call(Key { function: 7, ..KEY }, state, &mut regs)
        .unwrap();
    assert_eq!(val.to_bits(), (-0.0f64).to_bits());
    for key in [Key { module: 3, ..KEY }, Key { function: 9, ..KEY }] {
        assert_eq!(module.call(key, inputs, &mut regs), Err(Error::Entry));
    }
    assert_eq!(
        module.call(KEY, inputs, &mut regs[..3]),
        Err(Error::Arguments)
    );
    for wrong in [
        Inputs {
            state: &[],
            ..inputs
        },
        Inputs {
            arguments: &[],
            ..inputs
        },
        Inputs {
            captures: &[],
            ..inputs
        },
    ] {
        assert_eq!(module.call(KEY, wrong, &mut regs), Err(Error::Arguments));
    }
}

#[test]
fn limits_and_expected_environment_checked_before_decode() {
    let bytes = encode(source()).unwrap();
    let cost = Module::cost(&bytes, policy()).unwrap();
    assert_eq!(cost.input, bytes.len());
    assert_eq!(cost.registers, 4);
    let at = Policy {
        staging: cost.staging().unwrap(),
        ..policy()
    };
    assert_eq!(
        cost.decoded,
        Module::load(&bytes, at).unwrap().reserved_bytes()
    );
    assert_eq!(cost.decoded, 2 * 32 + 16 + 6 * 4 + 8);
    let reject = |p| Module::load(&bytes, p).err().unwrap();
    assert_eq!(
        reject(Policy { services: 0, ..at }),
        Error::Capability(NUMERIC)
    );
    assert_eq!(reject(Policy { entries: 1, ..at }), Error::Budget);
    assert_eq!(
        reject(Policy {
            staging: at.staging - 1,
            ..at
        }),
        Error::Budget
    );
    for limits in [
        Limits {
            words: 5,
            ..at.limits
        },
        Limits {
            constants: 0,
            ..at.limits
        },
        Limits {
            registers: 3,
            ..at.limits
        },
    ] {
        assert_eq!(reject(Policy { limits, ..at }), Error::Budget);
    }
    assert_eq!(
        reject(Policy {
            dependencies: &[],
            ..at
        }),
        Error::Dependency
    );
    assert_eq!(
        reject(Policy {
            dependencies: &[Dependency {
                module: 91,
                interface: 18
            }],
            ..at
        }),
        Error::Dependency
    );
    for identity in [
        Identity {
            adapter_version: 3,
            ..ID
        },
        Identity { layout: 8, ..ID },
        Identity { fields: 0, ..ID },
        Identity { module: 12, ..ID },
    ] {
        assert_eq!(reject(Policy { identity, ..at }), Error::Incompatible);
    }
}

#[test]
fn corruption_truncation_and_section_aliases_fail_before_publication() {
    let bytes = encode(source()).unwrap();
    for end in 0..bytes.len() {
        assert!(Module::load(&bytes[..end], policy()).is_err());
    }
    for i in 0..bytes.len() {
        let mut bad = bytes.clone();
        bad[i] ^= 0x80;
        assert!(
            Module::load(&bad, policy()).is_err(),
            "accepted change at {i}"
        );
    }
    let mut bad = bytes.clone();
    bad.push(0);
    assert!(Module::load(&bad, policy()).is_err());
    let mut alias = bytes;
    alias.copy_within(56..64, 80);
    assert_eq!(
        Module::load(&alias, policy()).err(),
        Some(Error::Format("overlapping sections"))
    );
    assert_eq!(storage(usize::MAX, 1, 0, 0), Err(Error::Budget));
}

#[test]
fn validates_each_body_even_when_the_first_is_valid() {
    fn check(body: Body<'_>) -> Error {
        let src = source();
        let bodies = [src.bodies[0], body];
        let source = Source {
            bodies: &bodies,
            ..src
        };
        let raw = encode::serialize(source).unwrap();
        let err = Module::load(&raw, policy()).err().unwrap();
        assert_eq!(encode(source).err(), Some(err));
        err
    }
    let last = source().bodies[1];
    assert_eq!(
        check(Body {
            function: KEY.function,
            ..last
        }),
        Error::Entry
    );
    assert_eq!(check(Body { version: 0, ..last }), Error::Entry);
    assert_eq!(
        check(Body {
            signature: Signature {
                arguments: u32::MAX,
                ..last.signature
            },
            ..last
        }),
        Error::Entry
    );
    for code in [
        &[Op::LoadKX as u32][..],
        &[abc(EXT_BASE, 0, 0, 0)],
        &[ad(Op::PushHandler as u8, 0, 0), RETURN],
        &[ad(Op::Jump as u8, 0, -1), RETURN],
        &[abc(Op::Move as u8, 0, 1, 0), RETURN],
        &[ad(Op::LoadK as u8, 0, 1), RETURN],
        &[abc(Op::Yield as u8, 0, 2, 2), RETURN],
        &[RETURN, RETURN],
    ] {
        assert!(matches!(check(Body { code, ..last }), Error::Bytecode(_)));
    }
}

#[cfg(feature = "portable-generator")]
#[test]
fn explicit_pause_requires_a_declared_capability_and_a_verified_suffix() {
    use crate::exec::{Resume, Suspend};
    let src = source();
    let mut body = src.bodies[1];
    body.signature.kind = Kind::Generator;
    const CODE: &[u32] = &[abc(Op::Yield as u8, 0, 2, 2), RETURN];
    body.code = CODE;
    let build = |b: Body<'_>| {
        encode(Source {
            bodies: &[b],
            ..src
        })
    };
    let bytes = build(body).unwrap();
    assert_eq!(
        Module::load(&bytes, policy()).err(),
        Some(Error::Capability(GENERATOR))
    );
    let enabled = Policy {
        services: SUPPORTED,
        ..policy()
    };
    let module = Module::load(&bytes, enabled).unwrap();
    let key = Key { function: 7, ..KEY };
    let fresh = || {
        module
            .generator(
                key,
                Inputs {
                    state: &[4.5],
                    ..Inputs::default()
                },
            )
            .unwrap()
    };
    let mut g = fresh();
    assert!(matches!(
        g.resume(Resume::Next(0.0)),
        Ok(Suspend::Yield(4.5))
    ));
    assert!(matches!(
        g.resume(Resume::Next(3.0)),
        Ok(Suspend::Done(3.0))
    ));
    assert!(g.done());
    let mut g = fresh();
    assert!(matches!(
        g.resume(Resume::Next(0.0)),
        Ok(Suspend::Yield(4.5))
    ));
    assert!(matches!(
        g.resume(Resume::Return(7.0)),
        Ok(Suspend::Done(7.0))
    ));
    let mut g = fresh();
    assert!(matches!(
        g.resume(Resume::Next(0.0)),
        Ok(Suspend::Yield(4.5))
    ));
    assert!(matches!(
        g.resume(Resume::Throw(9.0)),
        Ok(Suspend::Throw(9.0))
    ));
    for code in [
        &[CODE[0]][..],
        &[abc(Op::Yield as u8, 0, 1, 2), RETURN],
        &[abc(Op::Yield as u8, 0, 2, 0), RETURN],
        &[CODE[0], abc(EXT_BASE, 0, 0, 0), RETURN],
        &[CODE[0], ad(Op::LoadK as u8, 0, 2), RETURN],
    ] {
        assert!(matches!(
            build(Body { code, ..body }),
            Err(Error::Bytecode(_))
        ));
    }
}
