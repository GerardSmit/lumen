//! Build a small parser-free module and run the very same bytes on the host.
//! The application chooses module and entry IDs. Neither is a content hash.
use lumen_vm::bytecode::{
    insn::{abc, ad},
    portable::{package::*, Limits},
    Op,
};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().expect("pack_kernel OUTPUT");
    let identity = Identity {
        module: 74,
        adapter: 9,
        adapter_version: 1,
        layout: 17,
        fields: 1,
    };
    let update = [
        abc(Op::Mul as u8, 0, 0, 1),
        abc(Op::Add as u8, 0, 0, 2),
        ad(Op::LoadK as u8, 3, 0),
        abc(Op::Add as u8, 0, 0, 3),
        abc(Op::Return as u8, 0, 2, 0),
    ];
    let read = [abc(Op::Return as u8, 0, 2, 0)];
    let bodies = [
        Body {
            function: 6,
            version: 1,
            signature: Signature {
                arguments: 1,
                captures: 1,
                frame: 4,
                kind: Kind::Function,
            },
            code: &update,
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
            code: &read,
        },
    ];
    #[cfg(feature = "portable-generator")]
    if let Some(flag) = args.next() {
        assert_eq!(flag, "--versions");
        assert!(args.next().is_none());
        versions(std::path::Path::new(&path), identity, bodies);
        return;
    }
    assert!(args.next().is_none(), "unsupported packer option");
    let source = Source {
        identity,
        generation: 1,
        dependencies: &[],
        bodies: &bodies,
        constants: &[1.0],
    };
    let bytes = encode(source).expect("encode numeric module");
    let policy = Policy {
        identity,
        dependencies: &[],
        entries: bodies.len(),
        services: NUMERIC,
        limits: Limits {
            registers: 4,
            words: 6,
            constants: 1,
        },
        staging: 512,
    };
    let cost = Module::cost(&bytes, policy).unwrap();
    let module = Module::load(&bytes, policy).unwrap();
    let inputs = Inputs {
        arguments: &[5.0],
        captures: &[3.0],
        state: &[5.0],
    };
    let key = Key {
        module: identity.module,
        function: 6,
    };
    assert_eq!(module.call(key, inputs, &mut [0.0; 4]), Ok(21.0));
    std::fs::write(path, bytes).expect("write module");
    println!("{cost:?}");
}

/// Provide genuine separate modules. Never patch a validated byte stream
/// in place. Each generation changes its constant and all body versions.
#[cfg(feature = "portable-generator")]
fn versions(dir: &std::path::Path, identity: Identity, base: [Body<'_>; 2]) {
    std::fs::create_dir_all(dir).expect("create output directory");
    let paused = [
        abc(Op::Add as u8, 0, 0, 1),
        abc(Op::Yield as u8, 0, 2, 2),
        abc(Op::Add as u8, 0, 0, 2),
        ad(Op::LoadK as u8, 3, 0),
        abc(Op::Add as u8, 0, 0, 3),
        abc(Op::Return as u8, 0, 2, 0),
    ];
    let generator = Body {
        function: 8,
        version: 1,
        signature: Signature {
            kind: Kind::Generator,
            ..base[0].signature
        },
        code: &paused,
    };
    let mut bodies = [base[0], base[1], generator];
    for n in 1..=9 {
        for body in &mut bodies {
            body.version = n;
        }
        let name = if n == 9 {
            bodies[2].signature.frame += 1;
            "incompatible.lpk".to_owned()
        } else {
            format!("version-{n}.lpk")
        };
        let bytes = encode(Source {
            identity,
            generation: n,
            dependencies: &[],
            bodies: &bodies,
            constants: &[n as f64],
        })
        .unwrap();
        std::fs::write(dir.join(name), bytes).expect("write module");
    }
}
