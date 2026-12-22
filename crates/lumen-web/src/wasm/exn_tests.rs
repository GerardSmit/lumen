use std::rc::Rc;

use super::super::exec::{FuncImport, Host, Imports, Store, Val};
use super::super::parse::{decode, ValType};
use super::*;
use crate::wasm::test_util::{self as t, NoHost, EXN, EXTERN, I32, I64};

const VOID: u8 = 0x40;
const TRY: u8 = 0x06;
const CATCH: u8 = 0x07;
const THROW: u8 = 0x08;
const RETHROW: u8 = 0x09;
const THROW_REF: u8 = 0x0a;
const DELEGATE: u8 = 0x18;
const CATCH_ALL: u8 = 0x19;
const TRY_TABLE: u8 = 0x1f;
const END: u8 = 0x0b;
const BLOCK: u8 = 0x02;
const CALL: u8 = 0x10;
const CONST: u8 = 0x41;
const ADD: u8 = 0x6a;

/// Types used by every module here; functions and tags name them by index.
const T_VOID: u8 = 0;
const T_I32: u8 = 1; // [i32] -> []
const T_PAIR: u8 = 2; // [i32 i64] -> []
const T_RET: u8 = 3; // [] -> [i32]
const T_MAP: u8 = 4; // [i32] -> [i32]
const T_RET_PAIR: u8 = 5; // [] -> [i32 i64]
const T_RET_EXN: u8 = 6; // [] -> [i32 exnref]
const T_EXTERN: u8 = 7; // [externref] -> []

fn types() -> Vec<u8> {
    t::vec(&[
        t::func_type(&[], &[]),
        t::func_type(&[I32], &[]),
        t::func_type(&[I32, I64], &[]),
        t::func_type(&[], &[I32]),
        t::func_type(&[I32], &[I32]),
        t::func_type(&[], &[I32, I64]),
        t::func_type(&[], &[I32, EXN]),
        t::func_type(&[EXTERN], &[]),
    ])
}

fn import(name: &str, desc: &[u8]) -> Vec<u8> {
    let mut i = vec![1, b'm', name.len() as u8];
    i.extend(name.bytes());
    i.extend(desc);
    i
}

/// A module of functions `(type, body)` exported as `f0`, `f1`, ... (after the imported ones) and
/// of defined tags exported as `t0`, `t1`, ...
fn module(imports: &[Vec<u8>], tags: &[u8], funcs: &[(u8, &[u8])]) -> Vec<u8> {
    let count = |kind: u8| {
        imports
            .iter()
            .filter(|i| i[2 + 1 + i[2] as usize] == kind)
            .count()
    };
    let (imported_funcs, imported_tags) = (count(0), count(4));
    let mut exports = Vec::new();
    for i in 0..funcs.len() {
        exports.push(t::export(&format!("f{i}"), 0, (imported_funcs + i) as u32));
    }
    for i in 0..tags.len() {
        exports.push(t::export(&format!("t{i}"), 4, (imported_tags + i) as u32));
    }
    let tags: Vec<_> = tags.iter().map(|&ty| vec![0, ty]).collect();
    let indices: Vec<_> = funcs.iter().map(|&(ty, _)| vec![ty]).collect();
    let bodies: Vec<_> = funcs.iter().map(|&(_, code)| t::body(code)).collect();
    t::module(&[
        (1, types()),
        (2, t::vec(imports)),
        (3, t::vec(&indices)),
        (13, t::vec(&tags)),
        (7, t::vec(&exports)),
        (10, t::vec(&bodies)),
    ])
}

struct Instance {
    store: Store,
    inst: usize,
}

impl Instance {
    fn new(bytes: &[u8]) -> Instance {
        let mut store = Store::default();
        let module = decode(bytes).unwrap_or_else(|e| panic!("expected a valid module: {e}"));
        let inst = store.instantiate(module, Imports::default()).unwrap();
        Instance { store, inst }
    }

    fn addr(&self, name: &str) -> usize {
        self.store.export_addr(self.inst, name).expect("export").1
    }

    fn call_on(
        &mut self,
        host: &mut dyn Host,
        name: &str,
        args: &[Val],
    ) -> Result<Vec<Val>, Abort> {
        let addr = self.addr(name);
        self.store.invoke(addr, args.to_vec(), host, 0)
    }

    fn call(&mut self, name: &str, args: &[Val]) -> Result<Vec<Val>, Abort> {
        self.call_on(&mut NoHost, name, args)
    }

    fn i32(&mut self, name: &str, args: &[Val]) -> i32 {
        self.call(name, args)
            .unwrap_or_else(|e| panic!("{name}: {e}"))[0]
            .i32()
    }

    fn thrown(&mut self, name: &str, args: &[Val]) -> Rc<Exn> {
        match self.call(name, args) {
            Err(Abort::Throw(exn)) => exn,
            other => panic!("{name}: expected an exception, got {other:?}"),
        }
    }

    fn trap(&mut self, name: &str) -> String {
        match self.call(name, &[]) {
            Err(Abort::Trap(message)) => message,
            other => panic!("{name}: expected a trap, got {other:?}"),
        }
    }

    #[cfg(feature = "jit")]
    fn is_native(&self, name: &str) -> bool {
        self.store.native[self.inst]
            .as_ref()
            .is_some_and(|n| n.is_native(self.addr(name)))
    }
}

fn invalid(what: &str, bytes: &[u8]) {
    assert!(decode(bytes).is_err(), "expected an invalid module: {what}");
}

#[test]
fn an_uncaught_exception_leaves_with_its_tag_and_payload() {
    let m = module(
        &[],
        &[T_VOID, T_PAIR],
        &[(T_VOID, &[CONST, 7, 0x42, 9, THROW, 1])],
    );
    let mut i = Instance::new(&m);
    let exn = i.thrown("f0", &[]);
    assert_eq!(exn.tag, i.addr("t1"));
    assert_eq!(
        (exn.args[0].i32(), exn.args[1].i64(), exn.args.len()),
        (7, 9, 2)
    );
}

#[test]
fn try_table_catches_by_tag_and_passes_the_payload() {
    // The first matching clause wins; t0 and t1 have the same type.
    let f0 = [
        BLOCK, 0x7f, // t0 lands here with its payload
        BLOCK, 0x7f, // t1
        TRY_TABLE, VOID, 2, 0x00, 1, 0, 0x00, 0, 1, //
        0x20, 0, 0x04, VOID, CONST, 10, THROW, 0, 0x05, CONST, 20, THROW, 1, END, //
        END, 0x00, END, // t1: add 1
        CONST, 1, ADD, 0x0f, END,
    ];
    let mut i = Instance::new(&module(&[], &[T_I32, T_I32], &[(T_MAP, &f0)]));
    assert_eq!(i.i32("f0", &[Val::I32(1)]), 10);
    assert_eq!(i.i32("f0", &[Val::I32(0)]), 21);
}

#[test]
fn try_table_delivers_multi_value_payloads_and_references() {
    // f0: catch t0 -> [i32 i64]; f1: catch_ref t1 -> [i32 exnref]; f2: catch_all; f3: catch_all_ref
    // and throw_ref.
    let f0 = [
        BLOCK, T_RET_PAIR, TRY_TABLE, VOID, 1, 0x00, 0, 0, CONST, 3, 0x42, 4, THROW, 0, END, 0x00,
        END,
    ];
    let f1 = [
        BLOCK, T_RET_EXN, TRY_TABLE, VOID, 1, 0x01, 1, 0, CONST, 5, THROW, 1, END, 0x00, END,
    ];
    let f2 = [
        BLOCK, VOID, TRY_TABLE, VOID, 1, 0x02, 0, CONST, 5, THROW, 1, END, 0x00, END, CONST, 8,
    ];
    let f3 = [
        BLOCK, EXN, TRY_TABLE, VOID, 1, 0x03, 0, CONST, 6, THROW, 1, END, 0x00, END, THROW_REF,
    ];
    let m = module(
        &[],
        &[T_PAIR, T_I32],
        &[
            (T_RET_PAIR, &f0),
            (T_RET_EXN, &f1),
            (T_RET, &f2),
            (T_VOID, &f3),
        ],
    );
    let mut i = Instance::new(&m);
    let pair = i.call("f0", &[]).unwrap();
    assert_eq!((pair[0].i32(), pair[1].i64()), (3, 4));
    let caught = i.call("f1", &[]).unwrap();
    assert_eq!(caught[0].i32(), 5);
    assert!(matches!(&caught[1], Val::Exn(exn) if exn.tag == i.addr("t1")));
    assert_eq!(i.i32("f2", &[]), 8);
    let again = i.thrown("f3", &[]);
    assert_eq!((again.tag, again.args[0].i32()), (i.addr("t1"), 6));
}

#[test]
fn clause_labels_are_counted_outside_the_try_table() {
    // A clause that targets the function's own label returns from it.
    let f0 = [
        TRY_TABLE, VOID, 1, 0x00, 0, 0, CONST, 42, THROW, 0, END, 0x00,
    ];
    // A loop label: the exception restarts the loop, which counts the local down to zero.
    let f1 = [
        0x03, VOID, TRY_TABLE, VOID, 1, 0x02, 0, //
        0x20, 0, 0x45, 0x04, VOID, CONST, 9, 0x0f, END, //
        0x20, 0, CONST, 1, 0x6b, 0x21, 0, CONST, 0, THROW, 0, //
        END, END, 0x00,
    ];
    let mut i = Instance::new(&module(&[], &[T_I32], &[(T_RET, &f0), (T_MAP, &f1)]));
    assert_eq!(i.i32("f0", &[]), 42);
    assert_eq!(i.i32("f1", &[Val::I32(50)]), 9);
}

#[test]
fn legacy_catch_arms_match_in_order_and_fall_through_to_the_end() {
    // try { if (x == 0) nothing; else if (x == 1) throw t0(5); else throw t1 }
    // catch t0 => payload + 100, catch t1 => 200, catch_all => 300
    let f0 = [
        TRY, 0x7f, //
        0x20, 0, CONST, 1, 0x46, 0x04, VOID, CONST, 5, THROW, 0, END, //
        0x20, 0, CONST, 2, 0x46, 0x04, VOID, THROW, 1, END, //
        0x20, 0, CONST, 3, 0x46, 0x04, VOID, THROW, 2, END, //
        CONST, 1, //
        CATCH, 0, CONST, 0xe4, 0, ADD, //
        CATCH, 1, CONST, 0xc8, 1, //
        CATCH_ALL, CONST, 0xac, 2, END,
    ];
    let mut i = Instance::new(&module(&[], &[T_I32, T_VOID, T_VOID], &[(T_MAP, &f0)]));
    for (x, want) in [(0, 1), (1, 105), (2, 200), (3, 300)] {
        assert_eq!(i.i32("f0", &[Val::I32(x)]), want, "x = {x}");
    }
}

#[test]
fn a_try_without_arms_is_a_block() {
    let f0 = [TRY, 0x7f, CONST, 3, END];
    let f1 = [TRY, VOID, THROW, 0, END];
    let mut i = Instance::new(&module(&[], &[T_VOID], &[(T_RET, &f0), (T_VOID, &f1)]));
    assert_eq!(i.i32("f0", &[]), 3);
    assert_eq!(i.thrown("f1", &[]).tag, i.addr("t0"));
}

#[test]
fn operands_below_a_try_survive_and_operands_inside_are_dropped() {
    let legacy = [
        CONST, 40, TRY, 0x7f, CONST, 1, CONST, 1, CONST, 2, THROW, 0, CATCH, 0, END, ADD,
    ];
    let table = [
        CONST, 40, BLOCK, 0x7f, CONST, 9, TRY_TABLE, VOID, 1, 0x00, 0, 0, CONST, 1, CONST, 2,
        THROW, 0, END, 0x00, END, ADD,
    ];
    // A block parameter belongs to the try body.
    let param = [
        CONST, 40, CONST, 7, TRY, T_MAP, THROW, 0, CATCH, 0, END, ADD,
    ];
    let m = module(
        &[],
        &[T_I32],
        &[(T_RET, &legacy), (T_RET, &table), (T_RET, &param)],
    );
    let mut i = Instance::new(&m);
    assert_eq!(i.i32("f0", &[]), 42);
    assert_eq!(i.i32("f1", &[]), 42);
    assert_eq!(i.i32("f2", &[]), 47);
}

#[test]
fn rethrow_names_the_catch_by_depth() {
    // try { throw t0(1) } catch t0 { drop; try { throw t0(2) } catch t0 { drop; block { rethrow d } } }
    let body = |depth: u8| {
        vec![
            TRY, VOID, CONST, 1, THROW, 0, CATCH, 0, 0x1a, //
            TRY, VOID, CONST, 2, THROW, 0, CATCH, 0, 0x1a, //
            BLOCK, VOID, RETHROW, depth, END, END, END,
        ]
    };
    let (inner, outer) = (body(1), body(2));
    // A rethrow is caught by a try around the one it leaves.
    let caught = [
        TRY, 0x7f, TRY, VOID, CONST, 6, THROW, 0, CATCH_ALL, RETHROW, 0, END, CONST, 0, CATCH, 0,
        END,
    ];
    let m = module(
        &[],
        &[T_I32],
        &[(T_VOID, &inner), (T_VOID, &outer), (T_RET, &caught)],
    );
    let mut i = Instance::new(&m);
    assert_eq!(i.thrown("f0", &[]).args[0].i32(), 2);
    assert_eq!(i.thrown("f1", &[]).args[0].i32(), 1);
    assert_eq!(i.i32("f2", &[]), 6);
}

#[test]
fn delegate_skips_the_handlers_in_between() {
    // Outer try catches with +100, the middle one with +10; the innermost delegates past `depth`
    // labels (0: the middle try, 1: a block, 2: the outer try, 3: the caller).
    let body = |depth: u8| {
        vec![
            TRY, 0x7f, BLOCK, 0x7f, TRY, 0x7f, //
            TRY, 0x7f, CONST, 1, THROW, 0, DELEGATE, depth, //
            CATCH, 0, CONST, 10, ADD, END, END, //
            CATCH, 0, CONST, 0xe4, 0, ADD, END,
        ]
    };
    let bodies: Vec<_> = (0..4).map(body).collect();
    let completes = [TRY, 0x7f, CONST, 5, DELEGATE, 0];
    // The target is a try that is already in its catch arm: its own arms do not see the exception.
    let in_catch = [
        TRY, 0x7f, CONST, 1, THROW, 0, //
        CATCH, 0, 0x1a, TRY, 0x7f, CONST, 2, THROW, 0, DELEGATE, 0, //
        CATCH_ALL, CONST, 77, END,
    ];
    let mut funcs: Vec<(u8, &[u8])> = bodies.iter().map(|b| (T_RET, &b[..])).collect();
    funcs.push((T_RET, &completes));
    funcs.push((T_RET, &in_catch));
    let mut i = Instance::new(&module(&[], &[T_I32], &funcs));
    assert_eq!(i.i32("f0", &[]), 11);
    assert_eq!(i.i32("f1", &[]), 101);
    assert_eq!(i.i32("f2", &[]), 101);
    assert_eq!(i.thrown("f3", &[]).args[0].i32(), 1);
    assert_eq!(i.i32("f4", &[]), 5);
    assert_eq!(i.thrown("f5", &[]).args[0].i32(), 2);
}

#[test]
fn branches_leave_a_try_and_its_handlers() {
    // The exception after the `br` is outside the try, so nothing catches it.
    let f0 = [
        BLOCK, VOID, TRY, VOID, 0x0c, 1, CATCH_ALL, END, END, THROW, 0,
    ];
    let f1 = [
        BLOCK, VOID, TRY_TABLE, VOID, 1, 0x02, 0, 0x0c, 1, END, END, THROW, 0,
    ];
    // A loop that enters its try again after an exception.
    let f2 = [
        0x03, VOID, TRY, VOID, THROW, 0, CATCH_ALL, //
        0x20, 0, CONST, 1, 0x6b, 0x22, 0, 0x0d, 1, END, END, CONST, 4,
    ];
    let m = module(
        &[],
        &[T_VOID],
        &[(T_VOID, &f0), (T_VOID, &f1), (T_MAP, &f2)],
    );
    let mut i = Instance::new(&m);
    i.thrown("f0", &[]);
    i.thrown("f1", &[]);
    assert_eq!(i.i32("f2", &[Val::I32(100)]), 4);
}

#[test]
fn traps_are_not_caught() {
    let unreachable: &[u8] = &[0x00];
    let recursion: &[u8] = &[CALL, 1];
    let legacy = |f: u8| vec![TRY, VOID, CALL, f, CATCH_ALL, END];
    let table = |f: u8| vec![BLOCK, VOID, TRY_TABLE, VOID, 1, 0x02, 0, CALL, f, END, END];
    let (a, b, c, d) = (legacy(0), table(0), legacy(1), table(1));
    let in_place = [TRY, VOID, CONST, 1, CONST, 0, 0x6d, 0x1a, CATCH_ALL, END];
    let null = [
        BLOCK, VOID, TRY_TABLE, VOID, 1, 0x02, 0, 0xd0, EXN, THROW_REF, END, END,
    ];
    let noexn = [0xd0, 0x74, THROW_REF];
    let m = module(
        &[],
        &[T_VOID],
        &[
            (T_VOID, unreachable),
            (T_VOID, recursion),
            (T_VOID, &a),
            (T_VOID, &b),
            (T_VOID, &c),
            (T_VOID, &d),
            (T_VOID, &in_place),
            (T_VOID, &null),
            (T_VOID, &noexn),
        ],
    );
    // Debug-build interpreter frames are large; give the deep recursion room.
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut i = Instance::new(&m);
            for (name, want) in [
                ("f2", "unreachable"),
                ("f3", "unreachable"),
                ("f4", "call stack exhausted"),
                ("f5", "call stack exhausted"),
                ("f6", "divide by zero"),
                ("f7", "null exception"),
                ("f8", "null exception"),
            ] {
                let message = i.trap(name);
                assert!(message.contains(want), "{name}: {message}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

/// Catches everything `f` (function index) throws and returns 1, else 0, in both encodings.
fn guards(f: u8) -> [Vec<u8>; 2] {
    [
        vec![TRY, 0x7f, CALL, f, CONST, 0, CATCH_ALL, CONST, 1, END],
        vec![
            BLOCK, VOID, TRY_TABLE, VOID, 1, 0x02, 0, CALL, f, END, CONST, 0, 0x0f, END, CONST, 1,
        ],
    ]
}

struct Scripted(Abort);
impl Host for Scripted {
    fn call_host(
        &mut self,
        _: usize,
        _: &[Val],
        _: &[ValType],
        _: &mut Store,
    ) -> Result<Vec<Val>, Abort> {
        Err(self.0.clone())
    }
}

#[test]
fn a_host_import_can_throw_but_its_other_failures_pass() {
    let [legacy, table] = guards(0);
    let m = module(
        &[import("f", &[0, T_VOID])],
        &[],
        &[(T_RET, &legacy), (T_RET, &table)],
    );
    let void = crate::wasm::parse::FuncType {
        params: vec![],
        results: vec![],
    };
    let mut store = Store::default();
    let imports = Imports {
        funcs: vec![FuncImport::Host(0, void)],
        ..Imports::default()
    };
    let inst = store.instantiate(decode(&m).unwrap(), imports).unwrap();
    let mut i = Instance { store, inst };
    for name in ["f0", "f1"] {
        let mut host = Scripted(Abort::Throw(Exn::new(99, [])));
        assert_eq!(i.call_on(&mut host, name, &[]).unwrap()[0].i32(), 1);
        let mut host = Scripted(Abort::Host(Value::Num(5.0)));
        assert!(matches!(
            i.call_on(&mut host, name, &[]),
            Err(Abort::Host(Value::Num(5.0)))
        ));
        let mut host = Scripted("wasm: trap".into());
        assert!(matches!(
            i.call_on(&mut host, name, &[]),
            Err(Abort::Trap(_))
        ));
    }
}

#[test]
fn tags_are_shared_between_instances_by_identity() {
    let thrower = decode(&module(&[], &[T_I32], &[(T_VOID, &[CONST, 11, THROW, 0])])).unwrap();
    let catcher = [
        TRY, 0x7f, CALL, 0, CONST, 0, CATCH, 0, CATCH_ALL, CONST, 0x7f, END,
    ];
    let catcher = decode(&module(
        &[import("f", &[0, T_VOID]), import("t", &[4, 0, T_I32])],
        &[],
        &[(T_RET, &catcher)],
    ))
    .unwrap();
    let mut store = Store::default();
    let a = store
        .instantiate(Rc::clone(&thrower), Imports::default())
        .unwrap();
    let b = store.instantiate(thrower, Imports::default()).unwrap();
    let addr = |store: &Store, inst, name| store.export_addr(inst, name).unwrap().1;
    assert_ne!(addr(&store, a, "t0"), addr(&store, b, "t0"));
    for (tag_of, want) in [(a, 11), (b, -1)] {
        let imports = Imports {
            funcs: vec![FuncImport::Store(addr(&store, a, "f0"))],
            tag_addrs: vec![addr(&store, tag_of, "t0")],
            ..Imports::default()
        };
        let inst = store.instantiate(Rc::clone(&catcher), imports).unwrap();
        let f = addr(&store, inst, "f0");
        assert_eq!(
            store.invoke(f, vec![], &mut NoHost, 0).unwrap()[0].i32(),
            want
        );
    }
    // The imported tag must have the declared type.
    let other = store.alloc_tag(&[ValType::I64]);
    let imports = Imports {
        funcs: vec![FuncImport::Store(addr(&store, a, "f0"))],
        tag_addrs: vec![other],
        ..Imports::default()
    };
    assert!(store
        .instantiate(catcher, imports)
        .unwrap_err()
        .contains("tag"));
}

#[test]
fn exceptions_unwind_through_functions_without_handlers() {
    // f0 throws, f1 .. f3 only pass it on (natively with the JIT), f4 and f5 catch.
    let [legacy, table] = guards(3);
    let pass = |f: u8| vec![CONST, 1, CONST, 2, ADD, 0x1a, CALL, f];
    let (f1, f2, f3) = (pass(0), pass(1), pass(2));
    let m = module(
        &[],
        &[T_I32],
        &[
            (T_VOID, &[CONST, 1, THROW, 0]),
            (T_VOID, &f1),
            (T_VOID, &f2),
            (T_VOID, &f3),
            (T_RET, &legacy),
            (T_RET, &table),
        ],
    );
    let mut i = Instance::new(&m);
    for _ in 0..3 {
        assert_eq!(i.i32("f4", &[]), 1);
        assert_eq!(i.i32("f5", &[]), 1);
        assert_eq!(i.thrown("f3", &[]).args[0].i32(), 1);
    }
    #[cfg(feature = "jit")]
    if crate::wasm::native::enabled() {
        for name in ["f1", "f2", "f3"] {
            assert!(i.is_native(name), "{name} is interpreted");
        }
        assert!(!i.is_native("f0") && !i.is_native("f4") && !i.is_native("f5"));
    }
}

#[cfg(feature = "jit")]
#[test]
fn other_functions_stay_native_beside_tags_and_reference_signatures() {
    if !crate::wasm::native::enabled() {
        return;
    }
    let m = module(
        &[],
        &[T_EXTERN],
        &[
            (T_MAP, &[0x20, 0, CONST, 1, ADD]),
            (T_EXTERN, &[0x20, 0, THROW, 0]),
        ],
    );
    let mut i = Instance::new(&m);
    assert!(i.is_native("f0"));
    assert_eq!(i.i32("f0", &[Val::I32(4)]), 5);
    let exn = i.thrown("f1", &[Val::Extern(Value::Num(2.5))]);
    assert!(matches!(exn.args[0], Val::Extern(Value::Num(2.5))));
}

#[test]
fn exceptions_and_traps_cross_an_indirect_call_into_another_instance() {
    // The table's instance has a memory, so its code depends on its own instance state.
    let load = [CONST, 0, 0x28, 2, 0];
    let throws = [CONST, 21, THROW, 0];
    let a = t::module(&[
        (1, types()),
        (3, vec![3, T_RET, T_RET, T_RET]),
        (4, vec![1, 0x70, 0, 3]),
        (5, vec![1, 0, 1]),
        (13, vec![1, 0, T_I32]),
        (
            7,
            t::vec(&[t::export("table", 1, 0), t::export("t0", 4, 0)]),
        ),
        (9, vec![1, 0, CONST, 0, END, 3, 0, 1, 2]),
        (
            10,
            t::vec(&[t::body(&load), t::body(&throws), t::body(&[0x00])]),
        ),
        (11, vec![1, 0, CONST, 0, END, 1, 33]),
    ]);
    let call = [0x20, 0, 0x11, T_RET, 0];
    let guarded = [TRY, 0x7f, 0x20, 0, 0x11, T_RET, 0, CATCH, 0, END];
    let b = module(
        &[
            import("table", &[1, 0x70, 0, 3]),
            import("t", &[4, 0, T_I32]),
        ],
        &[],
        &[(T_MAP, &call), (T_MAP, &guarded)],
    );
    let mut store = Store::default();
    let a = store
        .instantiate(decode(&a).unwrap(), Imports::default())
        .unwrap();
    let tag = store.export_addr(a, "t0").unwrap().1;
    let imports = Imports {
        table_addr: Some(store.export_addr(a, "table").unwrap().1),
        tag_addrs: vec![tag],
        ..Imports::default()
    };
    let inst = store.instantiate(decode(&b).unwrap(), imports).unwrap();
    let mut i = Instance { store, inst };
    assert_eq!(i.i32("f0", &[Val::I32(0)]), 33);
    assert_eq!(i.thrown("f0", &[Val::I32(1)]).tag, tag);
    let unreachable = i.call("f0", &[Val::I32(2)]).unwrap_err().to_string();
    assert!(unreachable.contains("unreachable"), "{unreachable}");
    assert_eq!(i.i32("f1", &[Val::I32(1)]), 21);
    assert!(matches!(i.call("f1", &[Val::I32(2)]), Err(Abort::Trap(_))));
}

#[test]
fn an_exnref_global_keeps_an_exception_for_later() {
    let m = t::module(&[
        (1, types()),
        (3, vec![3, T_VOID, T_VOID, T_RET]),
        (13, vec![1, 0, T_I32]),
        (6, vec![1, EXN, 1, 0xd0, EXN, END]),
        (
            7,
            t::vec(&[
                t::export("f0", 0, 0),
                t::export("f1", 0, 1),
                t::export("f2", 0, 2),
            ]),
        ),
        (
            10,
            t::vec(&[
                t::body(&[
                    BLOCK, EXN, TRY_TABLE, VOID, 1, 0x03, 0, CONST, 12, THROW, 0, END, 0x00, END,
                    0x24, 0,
                ]),
                t::body(&[0x23, 0, THROW_REF]),
                t::body(&[0x23, 0, 0xd1]),
            ]),
        ),
    ]);
    let mut i = Instance::new(&m);
    assert_eq!(i.i32("f2", &[]), 1);
    i.trap("f1");
    i.call("f0", &[]).unwrap();
    assert_eq!(i.i32("f2", &[]), 0);
    assert_eq!(i.thrown("f1", &[]).args[0].i32(), 12);
}

#[test]
fn malformed_and_ill_typed_exception_code_is_rejected() {
    let bad = |what: &str, ty: u8, code: &[u8]| {
        invalid(what, &module(&[], &[T_I32, T_PAIR], &[(ty, code)]))
    };
    bad("throw of a missing tag", T_VOID, &[THROW, 2]);
    bad("throw without its payload", T_VOID, &[THROW, 0]);
    bad("throw with the wrong payload", T_VOID, &[0x42, 1, THROW, 0]);
    bad("throw_ref of an i32", T_VOID, &[CONST, 1, THROW_REF]);
    bad(
        "try_table with an unknown clause kind",
        T_VOID,
        &[TRY_TABLE, VOID, 1, 4, 0, END],
    );
    bad(
        "clause label out of range",
        T_VOID,
        &[TRY_TABLE, VOID, 1, 0x02, 1, END],
    );
    bad(
        "clause of a missing tag",
        T_RET,
        &[TRY_TABLE, VOID, 1, 0x00, 7, 0, END, CONST, 1],
    );
    bad(
        "clause payload does not match its label",
        T_VOID,
        &[TRY_TABLE, VOID, 1, 0x00, 0, 0, END],
    );
    bad(
        "catch_all to a label with values",
        T_RET,
        &[TRY_TABLE, VOID, 1, 0x02, 0, END, CONST, 1],
    );
    bad(
        "catch_all_ref to a label without values",
        T_VOID,
        &[TRY_TABLE, VOID, 1, 0x03, 0, END],
    );
    bad("unterminated try_table", T_VOID, &[TRY_TABLE, VOID, 0]);
    bad("catch without try", T_VOID, &[CATCH, 0, END]);
    bad(
        "catch in a block",
        T_VOID,
        &[BLOCK, VOID, CATCH, 0, 0x1a, END],
    );
    bad(
        "catch in a try_table",
        T_VOID,
        &[TRY_TABLE, VOID, 0, CATCH_ALL, END],
    );
    bad(
        "catch after catch_all",
        T_VOID,
        &[TRY, VOID, CATCH_ALL, CATCH, 0, 0x1a, END],
    );
    bad(
        "two catch_all arms",
        T_VOID,
        &[TRY, VOID, CATCH_ALL, CATCH_ALL, END],
    );
    bad(
        "catch of a missing tag",
        T_VOID,
        &[TRY, VOID, CATCH, 2, END],
    );
    bad(
        "catch arm leaves its payload",
        T_VOID,
        &[TRY, VOID, CATCH, 0, END],
    );
    bad(
        "catch arm without the result",
        T_RET,
        &[TRY, 0x7f, CONST, 1, CATCH_ALL, END],
    );
    bad(
        "rethrow outside of a catch",
        T_VOID,
        &[TRY, VOID, RETHROW, 0, CATCH_ALL, END],
    );
    bad(
        "rethrow out of range",
        T_VOID,
        &[TRY, VOID, CATCH_ALL, RETHROW, 9, END],
    );
    bad(
        "rethrow of the largest depth",
        T_VOID,
        &[RETHROW, 0xff, 0xff, 0xff, 0xff, 0x0f],
    );
    bad("delegate without try", T_VOID, &[BLOCK, VOID, DELEGATE, 0]);
    bad(
        "delegate after catch",
        T_VOID,
        &[TRY, VOID, CATCH_ALL, DELEGATE, 0],
    );
    bad("delegate out of range", T_VOID, &[TRY, VOID, DELEGATE, 1]);
    bad("else in a try", T_VOID, &[TRY, VOID, 0x05, END]);

    invalid("a tag type with results", &module(&[], &[T_RET], &[]));
    invalid("a tag of a missing type", &module(&[], &[40], &[]));
    invalid(
        "an imported tag of a missing type",
        &module(&[import("t", &[4, 0, 40])], &[], &[]),
    );
    invalid(
        "an unknown tag attribute",
        &module(&[import("t", &[4, 1, 0])], &[], &[]),
    );
    let tags = (13, vec![1, 0, 0]);
    let ty = (1, t::vec(&[t::func_type(&[], &[])]));
    invalid(
        "a missing exported tag",
        &t::module(&[ty.clone(), (7, t::vec(&[t::export("t", 4, 0)]))]),
    );
    invalid(
        "a tag section before the memories",
        &t::module(&[ty.clone(), tags.clone(), (5, vec![0])]),
    );
    invalid(
        "a tag section after the globals",
        &t::module(&[ty.clone(), (6, vec![0]), tags.clone()]),
    );
    invalid(
        "two tag sections",
        &t::module(&[ty.clone(), tags.clone(), tags.clone()]),
    );
    assert!(decode(&t::module(&[ty, (5, vec![0]), tags, (6, vec![0])])).is_ok());
}

#[test]
fn the_null_exception_type_is_a_subtype_of_exnref() {
    let ok = |code: &[u8]| decode(&module(&[], &[T_VOID], &[(T_VOID, code)])).is_ok();
    assert!(ok(&[0xd0, 0x74, THROW_REF]));
    assert!(ok(&[BLOCK, EXN, 0xd0, 0x74, END, 0x1a]));
    assert!(!ok(&[BLOCK, 0x74, 0xd0, EXN, END, 0x1a]));
    assert!(!ok(&[BLOCK, EXTERN, 0xd0, EXN, END, 0x1a]));
}
