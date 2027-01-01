use super::*;
use crate::{
    interp::{self, BufferEnv},
    verify, FunctionBuilder,
};
use BinaryOp::*;
use Type::*;

const LEVELS: [OptLevel; 4] = [
    OptLevel::Fast,
    OptLevel::Balanced,
    OptLevel::Speed,
    OptLevel::Size,
];

fn build(
    params: &[Type],
    results: &[Type],
    emit: impl FnOnce(&mut FunctionBuilder, &[Value]),
) -> Function {
    let mut f = Function::new(
        "opt-test",
        Signature::new(params.to_vec(), results.to_vec()),
    );
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let args = b.block_params(entry).to_vec();
    emit(&mut b, &args);
    b.finish();
    verify::verify(&f).unwrap();
    f
}

fn count(f: &Function, pred: impl Fn(&InstData) -> bool) -> usize {
    f.layout
        .iter()
        .flat_map(|b| &f.blocks[b.index()].insts)
        .filter(|&&i| pred(f.inst(i)))
        .count()
}

fn run(f: &Function, args: &[u64]) -> (Result<Vec<u64>, u32>, Vec<u8>) {
    let mut env = BufferEnv {
        mem: (0..256).map(|i| (i * 43) as u8).collect(),
    };
    (interp::run(f, &mut env, args), env.mem)
}

fn optimized(f: &Function, level: OptLevel, inputs: &[Vec<u64>]) -> Function {
    let mut out = f.clone();
    optimize_for_target(&mut out, level, true);
    verify::verify(&out).unwrap_or_else(|e| panic!("{level:?} {e}\n{out}"));
    for args in inputs {
        assert_eq!(
            run(&out, args),
            run(f, args),
            "{level:?} {args:?}\n{f}\n{out}"
        );
    }
    out
}

fn all(f: &Function, inputs: &[Vec<u64>]) {
    for level in LEVELS {
        optimized(f, level, inputs);
    }
    let mut worker = f.clone();
    optimize_in_background(&mut worker, true, &|| true).unwrap();
    verify::verify(&worker).unwrap();
    for args in inputs {
        assert_eq!(run(&worker, args), run(f, args), "background {args:?}\n{f}\n{worker}");
    }
}

#[test]
fn dominator_walk_preserves_sibling_order_and_scope_on_every_visit() {
    use crate::cfg::DomVisit;

    let f = build(&[I32], &[], |b, a| {
        let (one, two, inner) = (b.create_block(), b.create_block(), b.create_block());
        let (h, exit, back) = (b.create_block(), b.create_block(), b.create_block());
        b.brif(a[0], one, &[], two, &[]);
        b.switch_to_block(one);
        b.jump(inner, &[]);
        b.switch_to_block(two);
        b.jump(h, &[]);
        b.switch_to_block(inner);
        b.jump(h, &[]);
        b.switch_to_block(h);
        b.brif(a[0], back, &[], exit, &[]);
        b.switch_to_block(back);
        b.jump(h, &[]);
        b.switch_to_block(exit);
        b.ret(&[]);
    });
    let cfg = Cfg::new(&f);
    let children = cfg.dom_children();
    for skip in [false, true] {
        let mut next = vec![f.entry()];
        let mut active = Vec::new();
        let mut walk = cfg.dom_walk::<Block>();
        while let Some(event) = walk.next() {
            match event {
                DomVisit::Enter(b) => {
                    assert_eq!(next.pop(), Some(b));
                    next.extend(children[b.index()].iter().rev().copied());
                    for &p in &cfg.rpo {
                        let saved = !skip || p.0 % 2 == 0;
                        assert_eq!(active.contains(&p), saved && p != b && cfg.dominates(p, b));
                    }
                    if !skip || b.0 % 2 == 0 {
                        walk.save(b);
                        active.push(b);
                    }
                }
                DomVisit::Leave(b) => assert_eq!(active.pop(), Some(b)),
            }
        }
        assert!(next.is_empty());
    }
}

#[test]
fn temporary_code_drops_dead_paths_and_honors_cancellation() {
    let mut f = build(&[I32], &[I32], |b, a| {
        let (table, bad, done) = (b.create_block(), b.create_block(), b.create_block());
        let x = b.append_block_param(done, I32);
        let one = b.iconst_unique(I32, 1);
        let unused = b.iconst(I32, 9);
        b.binary(Imul, a[0], unused);
        b.brif_kept(one, table, &[], bad, &[]);
        b.switch_to_block(table);
        b.br_table(one, &[(bad, vec![]), (done, vec![a[0]])], (bad, &[]));
        b.switch_to_block(bad);
        b.trap(3);
        b.switch_to_block(done);
        b.ret(&[x]);
    });
    f.quick = true;
    let mut stopped = f.duplicate();
    assert!(stopped.quick);
    assert!(optimize_while(&mut stopped, OptLevel::Fast, false, &|| false).is_none());
    let out = optimized(&f, OptLevel::Fast, &[vec![0], vec![7], vec![u32::MAX.into()]]);
    assert_eq!(out.layout.len(), 3);
    assert_eq!(count(&out, |d| matches!(d, InstData::Jump { .. })), 2);
    assert_eq!(count(&out, |d| matches!(d, InstData::Binary { .. } | InstData::Trap { .. })), 0);
}

#[test]
fn speculative_optimization_stops_at_a_pass_boundary() {
    let mut f = build(&[I64], &[I64], |b, a| b.ret(&[a[0]]));
    let polls = std::cell::Cell::new(0);
    let stopped = optimize_in_background(&mut f, true, &|| {
        polls.set(polls.get() + 1);
        false
    });
    assert!(stopped.is_err());
    assert_eq!(polls.get(), 1);
}

#[test]
fn independent_decodes_compare_all_optimizer_inputs() {
    fn decode() -> Function {
        let mut f = build(&[I64], &[I64], |b, a| b.ret(&[a[0]]));
        f.import_function(Signature::new(vec![I64], vec![]), 4);
        f
    }

    let f = decode();
    assert_eq!(f, decode());
    let mut other = decode();
    other.set_cell(AliasClass::STACK, 16);
    assert_ne!(f, other);
    let mut other = decode();
    other.set_func_effects(FuncRef(0), CallEffects::READONLY);
    assert_ne!(f, other);
    let mut other = decode();
    other.sigs[0].params[0] = F64;
    assert_ne!(f, other);
}

#[test]
fn placement_refreshes_users_after_folding_an_address_and_moving_bits() {
    let mut f = build(&[I64, I32, I64], &[I64], |b, a| {
        let (yes, no) = (b.create_block(), b.create_block());
        let delta = b.iconst(I64, 8);
        let address = b.binary(Iadd, a[0], delta);
        let raw = b.load(MemKind::I64, address, 0);
        let float = b.convert(ConvOp::Bitcast, F64, raw);
        let packed = b.convert(ConvOp::Bitcast, I64, float);
        b.store(MemKind::I64, address, packed, 8);
        let limit = b.iconst(I32, 7);
        let ok = b.icmp(IntCC::Ult, a[1], limit);
        b.brif(ok, yes, &[], no, &[]);
        b.switch_to_block(yes);
        let value = b.select(ok, a[0], a[2]);
        b.ret(&[value]);
        b.switch_to_block(no);
        let twice = b.binary(Iadd, a[2], a[2]);
        b.ret(&[twice]);
    });
    let before = f.clone();
    let cfg = Cfg::new(&f);
    assert!(place::place(&mut f, &cfg));
    verify::verify(&f).unwrap();
    assert_eq!(count(&f, |i| matches!(i, InstData::Load { kind: MemKind::F64, offset: 8, .. })), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::Store { kind: MemKind::F64, offset: 16, .. })), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::IntCmp { .. })), 2);
    for args in [[0, 0, 7], [24, 6, 8], [32, 7, 42], [64, 8, u64::MAX]] {
        assert_eq!(run(&f, &args), run(&before, &args));
    }
}

#[test]
fn placement_rejects_an_overflowing_offset_before_rewriting_any_user() {
    let mut f = build(&[I64], &[I64], |b, a| {
        let delta = b.iconst(I64, 8);
        let address = b.binary(Iadd, a[0], delta);
        let first = b.load(MemKind::I64, address, 0);
        let last = b.load(MemKind::I64, address, i32::MAX);
        let sum = b.binary(Iadd, first, last);
        b.ret(&[sum]);
    });
    let cfg = Cfg::new(&f);
    place::place(&mut f, &cfg);
    verify::verify(&f).unwrap();
    assert_eq!(count(&f, |i| matches!(i, InstData::Load { offset: 0, .. })), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::Load { offset: i32::MAX, .. })), 1);
}

#[test]
fn liveness_keeps_both_checked_results_and_a_trapping_read() {
    let mut f = build(&[I32, I32, I64, I32], &[I32], |b, a| {
        let join = b.create_block();
        let value = b.append_block_param(join, I32);
        b.append_block_param(join, I32);
        let (sum, overflow) = b.checked_binary(CheckedOp::IaddOv, a[0], a[1]);
        let unused = b.binary(Isub, a[0], a[1]);
        b.load(MemKind::I32, a[2], 0);
        let dead = b.load_with(MemKind::I32, a[2], 4, MemFlags::DEFAULT.notrap());
        b.brif(a[3], join, &[sum, unused], join, &[overflow, dead]);
        b.switch_to_block(join);
        b.ret(&[value]);
    });
    let before = f.clone();
    dce(&mut f);
    verify::verify(&f).unwrap();
    assert_eq!(f.blocks[f.layout[1].index()].params.len(), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::CheckedBinary { .. })), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::Binary { .. })), 0);
    assert_eq!(count(&f, |i| matches!(i, InstData::Load { .. })), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::Load { offset: 0, .. })), 1);
    for args in [[0, 0, 8, 0], [1, 2, 12, 1], [i32::MAX as u64, 1, 16, 0], [i32::MAX as u64, 1, 16, 1]] {
        assert_eq!(run(&f, &args), run(&before, &args));
    }
}

#[test]
fn loop_predecessors_keep_all_live_successor_slots_and_clear_previous_rows() {
    use crate::told::{add_incoming, Incoming};
    let f = build(&[I32], &[], |b, a| {
        let (h, done) = (b.create_block(), b.create_block());
        b.jump(h, &[]);
        b.switch_to_block(h);
        b.br_table(a[0], &[(h, vec![]), (done, vec![]), (done, vec![])], (done, &[]));
        b.switch_to_block(done);
        b.ret(&[]);
    });
    let cfg = Cfg::new(&f);
    let mut edges = Incoming::ordered(cfg.rpo.len());
    let mut fold = vec![None; f.blocks.len()];
    for (chosen, slots) in [(None, vec![1, 2, 3]), (Some(2), vec![2]), (Some(0), vec![])] {
        edges.clear();
        fold[cfg.rpo[1].index()] = chosen;
        let mut from = Vec::new();
        for &b in &cfg.rpo {
            add_incoming(&mut edges, &f, &cfg, b, &cfg.rpo_index, &fold, |p| from.push(p));
        }
        assert!(edges[0].is_empty());
        assert_eq!(&edges[1], &[(0, 0)]);
        assert_eq!(&edges[2], slots.iter().map(|&s| (1, s)).collect::<Vec<_>>().as_slice());
        assert_eq!(from, if slots.is_empty() { vec![0] } else { vec![0, 1] });
    }
}

#[test]
fn dominance_matches_reachability_after_cutting_each_block() {
    // The cycle has two distinct entry points and a self-edge, with
    // repeated targets on a table. The last block is unreachable.
    let f = build(&[I32], &[], |b, a| {
        let (x, y, z) = (b.create_block(), b.create_block(), b.create_block());
        let (p, q, dead) = (b.create_block(), b.create_block(), b.create_block());
        b.br_table(a[0], &[(x, vec![]), (y, vec![]), (x, vec![])], (x, &[]));
        b.switch_to_block(x);
        b.brif(a[0], x, &[], z, &[]);
        b.switch_to_block(y);
        b.brif(a[0], x, &[], p, &[]);
        b.switch_to_block(z);
        b.brif(a[0], y, &[], q, &[]);
        b.switch_to_block(p);
        b.jump(q, &[]);
        b.switch_to_block(q);
        b.ret(&[]);
        b.switch_to_block(dead);
        b.ret(&[]);
    });
    let cfg = Cfg::new(&f);
    let entry = f.entry();
    let x = f.layout[1];
    let y = f.layout[2];
    assert_eq!(f.successors(entry).collect::<Vec<_>>(), [x, y, x, x]);
    assert_eq!(&cfg.succs[entry.index()], &[x, y]);
    assert_eq!(cfg.idom[f.layout.last().unwrap().index()], None);
    for &cut in &f.layout {
        let mut open = vec![entry];
        let mut seen = vec![false; f.blocks.len()];
        while let Some(b) = open.pop() {
            if b != cut && !std::mem::replace(&mut seen[b.index()], true) {
                open.extend(f.successors(b));
            }
        }
        for &b in &f.layout {
            assert_eq!(cfg.dominates(cut, b), !seen[b.index()], "{cut} dominating {b}");
        }
    }
}

#[test]
fn hoisting_handles_existing_and_missing_preheaders_in_one_pass() {
    for invariant in [false, true] {
        let mut f = build(&[I32, I32], &[I32], |b, a| {
            let [first, between, second, exit] = std::array::from_fn(|_| b.create_block());
            let left = b.append_block_param(first, I32);
            let factor = b.append_block_param(between, I32);
            let i = b.append_block_param(second, I32);
            let (zero, one) = (b.iconst(I32, 0), b.iconst(I32, 1));
            b.brif(a[0], first, &[a[0]], between, &[a[1]]);
            b.switch_to_block(first);
            let v = if invariant { b.binary(Imul, a[1], a[1]) } else { left };
            let next = b.binary(Isub, left, one);
            b.brif(next, first, &[next], between, &[v]);
            b.switch_to_block(between);
            b.jump(second, &[zero]);
            b.switch_to_block(second);
            let product = b.binary(Imul, factor, a[1]);
            let next = b.binary(Iadd, i, one);
            let more = b.icmp(IntCC::Ult, next, a[0]);
            b.brif(more, second, &[next], exit, &[]);
            b.switch_to_block(exit);
            b.ret(&[product]);
        });
        let before = f.clone();
        let mut slot = None;
        assert!(crate::licm::licm_cached(&mut f, &mut slot));
        verify::verify(&f).unwrap();
        assert_eq!(f.layout.len(), before.layout.len() + usize::from(invariant));
        for lp in slot.as_ref().unwrap().natural_loops() {
            for b in &lp.blocks {
                assert!(f.blocks[b.index()].insts.iter().all(|&i| !matches!(f.inst(i), InstData::Binary { op: Imul, .. })));
            }
        }
        assert!(!crate::licm::licm_cached(&mut f, &mut slot));
        for pair in [[0, 5], [1, 7], [5, 9]] {
            assert_eq!(run(&f, &pair), run(&before, &pair));
        }
    }
}

#[test]
fn levels_and_loop_growth() {
    for (name, level) in ["fast", "balanced", "speed", "size"]
        .into_iter()
        .zip(LEVELS)
    {
        assert_eq!(name.parse::<OptLevel>(), Ok(level));
    }
    assert!("unknown".parse::<OptLevel>().is_err());
    assert_eq!(OptLevel::default(), OptLevel::Balanced);
    let f = build(&[I32], &[I32], |b, a| {
        let header = b.create_block();
        let body = b.create_block();
        let exit = b.create_block();
        let i = b.append_block_param(header, I32);
        let x = b.append_block_param(header, I32);
        let zero = b.iconst(I32, 0);
        let one = b.iconst(I32, 1);
        let n = b.iconst(I32, 4);
        b.jump(header, &[zero, a[0]]);
        b.switch_to_block(header);
        let test = b.icmp(IntCC::Ult, i, n);
        b.brif(test, body, &[], exit, &[]);
        b.switch_to_block(body);
        let next = b.binary(Iadd, i, one);
        let y = b.binary(Bxor, x, i);
        b.jump(header, &[next, y]);
        b.switch_to_block(exit);
        b.ret(&[x]);
    });
    for level in LEVELS {
        let out = optimized(&f, level, &[vec![0], vec![7]]);
        assert_eq!(
            Cfg::new(&out).natural_loops().is_empty(),
            matches!(level, OptLevel::Balanced | OptLevel::Speed)
        );
    }
}

#[test]
fn parallel_edges_to_a_join_do_not_assume_either_condition() {
    let f = build(&[I32, I32, I32], &[I32], |b, a| {
        let join = b.create_block();
        let value = b.append_block_param(join, I32);
        b.brif(a[0], join, &[a[1]], join, &[a[2]]);
        b.switch_to_block(join);
        b.trap_if(a[0], 42);
        b.ret(&[value]);
    });
    all(&f, &[vec![0, 7, 9], vec![1, 8, 3], vec![2, 4, 6]]);
}

#[test]
fn repeated_guards_keep_first_trap_and_scope() {
    let f = build(&[I32, I32], &[I32], |b, a| {
        let left = b.create_block();
        let right = b.create_block();
        b.brif(a[0], left, &[], right, &[]);
        b.switch_to_block(left);
        b.trap_if(a[1], 11);
        b.trap_if(a[1], 12);
        let v = b.select(a[1], a[1], a[0]);
        b.ret(&[v]);
        b.switch_to_block(right);
        b.trap_if(a[1], 13);
        b.ret(&[a[0]]);
    });
    for level in LEVELS {
        let out = optimized(&f, level, &[vec![0, 0], vec![0, 1], vec![2, 0], vec![2, 7]]);
        assert_eq!(count(&out, |d| matches!(d, InstData::TrapIf { .. })), 2);
        assert_eq!(count(&out, |d| matches!(d, InstData::Select { .. })), 0);
    }
}

#[test]
fn adjacent_guards_share_bounds_on_every_level() {
    let f = build(&[I32, I32], &[I32], |b, a| {
        let small = b.create_block();
        let other = b.create_block();
        let limit = b.iconst(I32, 99);
        let inside = b.icmp(IntCC::Uge, limit, a[0]);
        b.brif(inside, small, &[], other, &[]);
        b.switch_to_block(small);
        let wide = b.iconst(I32, 256);
        let outside = b.icmp(IntCC::Uge, a[0], wide);
        b.trap_if(outside, 7);
        let ordered = b.icmp(IntCC::Slt, a[0], a[1]);
        b.trap_if(ordered, 8);
        let redundant = b.icmp(IntCC::Sgt, a[1], a[0]);
        b.trap_if(redundant, 9);
        b.ret(&[a[0]]);
        b.switch_to_block(other);
        // The fallthrough proves x > 99. A smaller cutoff cannot succeed.
        let cutoff = b.iconst(I32, 20);
        let lower = b.icmp(IntCC::Ule, a[0], cutoff);
        b.ret(&[lower]);
    });
    let args = [
        vec![0, 0],
        vec![98, 99],
        vec![99, 99],
        vec![100, 0],
        vec![u32::MAX as u64, 0],
    ];
    for level in LEVELS {
        let out = optimized(&f, level, &args);
        assert_eq!(
            count(&out, |d| matches!(d, InstData::TrapIf { .. })),
            1,
            "{out}"
        );
        assert_eq!(
            count(&out, |d| matches!(d, InstData::IntCmp { .. })),
            2,
            "{out}"
        );
    }
}

#[test]
fn adjacent_guard_implications_match_each_signed_and_unsigned_order() {
    use IntCC::*;
    const TESTS: [IntCC; 10] = [Eq, Ne, Ult, Ule, Ugt, Uge, Slt, Sle, Sgt, Sge];
    for ty in [I32, I64] {
        let max = eval::norm(ty, u64::MAX);
        let sign = (max >> 1) + 1;
        let points = [0, 1, 2, 7, 8, sign - 1, sign, sign + 1, max - 1, max];
        for known in TESTS {
            for &k in &points {
                let mut operands = None;
                let f = build(&[ty], &[I32], |b, a| {
                    let c = b.iconst(ty, k as i64);
                    let cond = b.icmp(known, a[0], c);
                    let bounds = points.map(|q| b.iconst(ty, q as i64));
                    operands = Some((a[0], cond, bounds));
                    b.ret(&[cond]);
                });
                let (a, cond, bounds) = operands.unwrap();
                for (q, c) in points.into_iter().zip(bounds) {
                    for want in TESTS {
                        for taken in [false, true] {
                            let Some(proved) = ranges::adjacent(&f, cond, taken, want, a, c) else {
                                continue;
                            };
                            for &x in &points {
                                if (eval::icmp(known, ty, x, k) != 0) == taken {
                                    assert_eq!(
                                        proved,
                                        eval::icmp(want, ty, x, q) != 0,
                                        "{ty:?} {x} {known:?} {k} is {taken}, {x} {want:?} {q}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn chains_of_compares_with_constants_go_the_same_way() {
    use IntCC::*;
    const TESTS: [IntCC; 10] = [Eq, Ne, Ult, Ule, Ugt, Uge, Slt, Sle, Sgt, Sge];
    const POINTS: [i64; 13] = [-1, 0, 1, 5, 62, 63, 64, 65, 94, 95, 255, 256, 700];
    fn chain(b: &mut FunctionBuilder, x: Value, next: &mut impl FnMut(usize) -> usize, path: i64, left: usize) {
        let ty = b.func.value_type(x);
        let mut cond = None;
        for _ in 0..1 + next(3) {
            let c = b.iconst(ty, POINTS[next(POINTS.len())]);
            let one = b.icmp(TESTS[next(TESTS.len())], x, c);
            cond = Some(cond.map_or(one, |all| b.binary(Bor, all, one)));
        }
        let (no, yes) = (b.create_block(), b.create_block());
        b.brif(cond.unwrap(), yes, &[], no, &[]);
        for (k, block) in [no, yes].into_iter().enumerate() {
            b.switch_to_block(block);
            let path = 2 * path + k as i64;
            if left == 0 {
                let path = b.iconst(I32, path);
                b.ret(&[path]);
            } else {
                chain(b, x, next, path, left - 1);
            }
        }
    }
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 33) as usize % n
    };
    for _ in 0..500 {
        let ty = [I32, I64][next(2)];
        let inputs = POINTS.iter().flat_map(|&p| [p - 1, p, p + 1]).map(|p| vec![eval::norm(ty, p as u64)]);
        all(&build(&[ty], &[I32], |b, a| chain(b, a[0], &mut next, 1, 3)), &inputs.collect::<Vec<_>>());
    }
}

#[test]
fn signed_induction_removes_unsigned_bounds_guard_only_when_proven() {
    for start in [-1, 0] {
        let f = build(&[I32], &[I32], |b, a| {
            let header = b.create_block();
            let body = b.create_block();
            let exit = b.create_block();
            let i = b.append_block_param(header, I32);
            let sum = b.append_block_param(header, I32);
            let initial = b.iconst(I32, start);
            let one = b.iconst(I32, 1);
            let scale = b.iconst(I32, 13);
            b.jump(header, &[initial, a[0]]);
            b.switch_to_block(header);
            let more = b.icmp(IntCC::Slt, i, a[0]);
            b.brif(more, body, &[], exit, &[]);
            b.switch_to_block(body);
            let oob = b.icmp(IntCC::Uge, i, a[0]);
            b.trap_if(oob, 9);
            let scaled = b.binary(Imul, i, scale);
            let total = b.binary(Iadd, sum, scaled);
            let next = b.binary(Iadd, i, one);
            b.jump(header, &[next, total]);
            b.switch_to_block(exit);
            b.ret(&[sum]);
        });
        let inputs = &[vec![0], vec![1], vec![57], vec![u32::MAX as u64]];
        all(&f, inputs);
        let out = optimized(&f, OptLevel::Speed, inputs);
        assert_eq!(
            count(&out, |d| matches!(d, InstData::TrapIf { .. })),
            usize::from(start < 0),
            "{out}"
        );
        assert_eq!(
            count(&out, |d| matches!(d, InstData::Binary { op: Imul, .. })),
            0
        );
    }
}

#[test]
fn only_a_converted_integer_is_what_it_was_with_zero_added() {
    use Type::{F64, I64};
    for (from, sums) in [(I64, 0), (F64, 1)] {
        let f = build(&[from], &[F64], |b, p| {
            let x = if from == I64 { b.convert(ConvOp::FromSint, F64, p[0]) } else { p[0] };
            let zero = b.f64const(0.0);
            let sum = b.binary(BinaryOp::Fadd, x, zero);
            b.ret(&[sum]);
        });
        let inputs = [0, 1, u64::MAX, 1 << 63, 1.5f64.to_bits()].map(|x| vec![x]);
        let g = optimized(&f, OptLevel::Balanced, &inputs);
        assert_eq!(count(&g, |i| matches!(i, InstData::Binary { op: BinaryOp::Fadd, .. })), sums, "{g}");
    }
}

#[test]
fn mask_ranges_and_unsigned_strength_reduction() {
    for ty in [I32, I64] {
        let f = build(&[ty], &[ty], |b, a| {
            let eight = b.iconst(ty, 8);
            let mask = b.iconst(ty, 255);
            let low = b.binary(Urem, a[0], eight);
            let and = b.binary(Band, low, mask);
            let outside = b.icmp(IntCC::Uge, and, eight);
            b.trap_if(outside, 8);
            let div = b.binary(Udiv, a[0], eight);
            let x = b.binary(Imul, div, eight);
            let result = b.binary(Bor, x, and);
            b.ret(&[result]);
        });
        for level in LEVELS {
            let out = optimized(
                &f,
                level,
                &[vec![0], vec![7], vec![8], vec![1u64 << 63], vec![u64::MAX]],
            );
            assert_eq!(
                count(&out, |d| matches!(
                    d,
                    InstData::Binary {
                        op: Imul | Udiv | Urem,
                        ..
                    }
                )),
                0
            );
            if matches!(level, OptLevel::Speed | OptLevel::Size) {
                assert_eq!(
                    count(&out, |d| matches!(d, InstData::TrapIf { .. })),
                    0,
                    "{out}"
                );
            }
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Binary { op: Band, .. })),
                1
            );
        }
    }
}

#[test]
fn index_conversion_rejects_nonintegral_and_overflowing_inputs() {
    for (ty, bounded) in [(I32, true), (I64, true), (I32, false), (I64, false)] {
        let f = build(&[F64], &[ty], |b, a| {
            let miss = b.create_block();
            let i = if bounded { b.index_from_f64(a[0], ty, miss) } else { b.integer_from_f64(a[0], ty, miss) };
            b.ret(&[i]);
            b.switch_to_block(miss);
            b.trap(4);
        });
        let inputs: Vec<_> = [
            f64::NAN,
            f64::INFINITY,
            -1.5,
            0.0,
            -0.0,
            -1.,
            1.,
            1.5,
            2147483648.,
            i64::MAX as f64,
            i64::MIN as f64,
        ]
        .map(|n| vec![n.to_bits()])
        .into();
        all(&f, &inputs);
        for &idx in &[0, 1, 2, 7] {
            assert_eq!(run(&f, &inputs[idx]).0, Err(4));
        }
        // An index of 2^63 can become the greatest integer, which no bound allows.
        match run(&f, &inputs[9]).0 {
            Ok(i) => assert!(bounded && ty == I64 && i == [i64::MAX as u64], "{i:?}"),
            Err(trap) => assert_eq!(trap, 4),
        }
        assert_eq!(run(&f, &inputs[8]).0.is_ok(), ty == I64);
    }
}

#[test]
fn a_value_compared_with_large_numbers_is_one_of_them_behind_that() {
    // Any of three, and then which.
    let f = build(&[I32], &[I32], |b, a| {
        let is = |b: &mut FunctionBuilder, n: i64| {
            let n = b.iconst(I32, n);
            b.icmp(IntCC::Eq, a[0], n)
        };
        let (known, other, first, rest) = (b.create_block(), b.create_block(), b.create_block(), b.create_block());
        let (x, y, z) = (is(b, 1000), is(b, 70_000), is(b, 3_000_000));
        let any = b.binary(Bor, x, y);
        let any = b.binary(Bor, any, z);
        b.brif(any, known, &[], other, &[]);
        b.switch_to_block(other);
        let none = b.iconst(I32, 7);
        b.ret(&[none]);
        b.switch_to_block(known);
        let not_first = b.iconst(I32, 1000);
        let not_first = b.icmp(IntCC::Ne, a[0], not_first);
        b.brif(not_first, rest, &[], first, &[]);
        b.switch_to_block(first);
        let five = b.iconst(I32, 5);
        let sum = b.binary(Iadd, a[0], five);
        b.ret(&[sum]);
        b.switch_to_block(rest);
        // Nothing else can be there.
        let (last, never) = (b.create_block(), b.create_block());
        let (y, z) = (is(b, 70_000), is(b, 3_000_000));
        let any = b.binary(Bor, z, y);
        b.brif(any, last, &[], never, &[]);
        b.switch_to_block(never);
        b.trap(3);
        b.switch_to_block(last);
        let most = b.iconst(I32, 3_000_001);
        let low = b.icmp(IntCC::Ult, a[0], most);
        let wrong = is(b, 5_000_000);
        let two = b.iconst(I32, 2);
        let wrong = b.binary(Imul, wrong, two);
        let r = b.binary(Iadd, low, wrong);
        b.ret(&[r]);
    });
    let inputs: Vec<Vec<u64>> = [0, 5, 1000, 1001, 70_000, 3_000_000, 5_000_000].map(|n| vec![n]).to_vec();
    all(&f, &inputs);
    for level in LEVELS {
        let out = optimized(&f, level, &inputs);
        assert_eq!(count(&out, |i| matches!(i, InstData::Trap { .. })), 0, "{level:?}\n{out}");
        assert_eq!(count(&out, |i| matches!(i, InstData::Binary { op: Iadd | Imul, .. })), 0, "{level:?}\n{out}");
    }
}

#[test]
fn different_guards_on_a_diamond_do_not_leak() {
    for ty in [I32, I64] {
        for cc in [
            IntCC::Ult,
            IntCC::Slt,
            IntCC::Sge,
            IntCC::Uge,
            IntCC::Eq,
            IntCC::Ne,
        ] {
            let f = build(&[ty, ty], &[I32], |b, a| {
                let left = b.create_block();
                let right = b.create_block();
                let join = b.create_block();
                let test = b.icmp(cc, a[0], a[1]);
                b.brif(test, left, &[], right, &[]);
                b.switch_to_block(left);
                let lt = b.icmp(IntCC::Ult, a[0], a[1]);
                b.trap_if(lt, 5);
                b.jump(join, &[]);
                b.switch_to_block(right);
                let gt = b.icmp(IntCC::Sgt, a[1], a[0]);
                b.trap_if(gt, 6);
                b.jump(join, &[]);
                b.switch_to_block(join);
                b.ret(&[test]);
            });
            let sign = 1u64 << (ty.bits() - 1);
            let vals = [0, 1, 47, sign - 1, sign, sign + 1, u64::MAX];
            let inputs: Vec<_> = vals
                .into_iter()
                .flat_map(|a| vals.map(|b| vec![a, b]))
                .collect();
            all(&f, &inputs);
        }
    }
}

#[test]
fn vector_copy_reads_every_source_before_writing() {
    for bytes in [4, 12, 16, 20, 32, 48, 128] {
        for clear in [false, true] {
            let f = build(&[I64, I64], &[], |b, a| {
                b.copy_words(a[0], 1, (!clear).then_some((a[1], 1)), bytes);
                b.ret(&[]);
            });
            let inputs = &[
                vec![0, 0],
                vec![8, 0],
                vec![0, 12],
                vec![19, 21],
                vec![33, 64],
            ];
            all(&f, inputs);
            let out = optimized(&f, OptLevel::Speed, inputs);
            let vectors = |d: &InstData| {
                matches!(
                    d,
                    InstData::Store {
                        kind: MemKind::V128,
                        ..
                    }
                )
            };
            assert_eq!(count(&out, vectors), bytes as usize / 16, "{out}");
            let mut scalar = f.clone();
            optimize_for_target(&mut scalar, OptLevel::Speed, false);
            assert_eq!(count(&scalar, vectors), 0);
            crate::aarch64::compile(&out, &crate::aarch64::Config::host(None)).unwrap();
            crate::x64::compile(&out, &crate::x64::Config::host(None)).unwrap();
            #[cfg(target_arch = "x86_64")]
            {
                let code = crate::x64::compile(&out, &crate::x64::Config::host(None)).unwrap();
                let (_keep, addrs) = crate::x64::load(&[code], |_, _| None).unwrap();
                // SAFETY: this test emits a host-ABI function taking two pointers,
                // both valid for the copied range, with code kept live by _keep.
                let copy: extern "C" fn(*mut u8, *const u8) =
                    unsafe { std::mem::transmute(addrs[0] as usize) };
                let mut mem: Vec<u8> = (0..256).map(|i| (i * 43) as u8).collect();
                copy(mem.as_mut_ptr().wrapping_add(8), mem.as_ptr());
                assert_eq!(mem, run(&f, &[8, 0]).1);
            }
        }
    }
}

fn lane_add(src_offset: i32, packed: bool, observer: bool) -> Function {
    build(&[I64, I32], &[], |b, a| {
        let flags = if packed {
            MemFlags::DEFAULT.packable()
        } else {
            MemFlags::DEFAULT
        };
        for i in 0..4 {
            let v = b.load_with(MemKind::I32, a[0], src_offset + i * 4, flags);
            let x = b.binary(Iadd, v, a[1]);
            b.store_with(MemKind::I32, a[0], x, i * 4, flags);
            if observer && i == 1 {
                let y = b.load_with(MemKind::I32, a[0], 4, flags);
                b.store(MemKind::I32, a[0], y, 80);
            }
        }
        b.ret(&[]);
    })
}

#[test]
fn a_wider_load_does_not_inherit_a_fields_length_bound() {
    fn check(f: &Function, kind: MemKind) {
        verify::verify(f).unwrap();
        let mut loads = f.layout.iter().flat_map(|b| &f.blocks[b.index()].insts)
            .filter(|&&i| matches!(f.inst(i), InstData::Load { .. }));
        let &i = loads.next().unwrap();
        assert!(matches!(*f.inst(i), InstData::Load { kind: k, .. } if k == kind));
        assert_ne!(f.mem_flags(i).holds, Holds::Length);
        assert!(loads.next().is_none());
    }

    let mut lanes = lane_add(32, true, false);
    let insts = lanes.blocks[lanes.entry().index()].insts.to_vec();
    for i in insts {
        if matches!(lanes.inst(i), InstData::Load { .. }) {
            lanes.set_mem_flags(i, lanes.mem_flags(i).length());
        }
    }
    assert!(vector::vectorize(&mut lanes));
    check(&lanes, MemKind::V128);

    let mut word = build(&[I64], &[], |b, a| {
        let flags = MemFlags::new(AliasClass::STACK).notrap().writeback();
        let (head, end) = (b.create_block(), b.create_block());
        b.jump(head, &[]);
        b.switch_to_block(head);
        let old = b.load_with(MemKind::I32, a[0], 0, flags.length());
        let zero = b.iconst(I32, 0);
        b.store_with(MemKind::I32, a[0], zero, 0, flags);
        let more = b.icmp(IntCC::Ne, old, zero);
        b.brif(more, head, &[], end, &[]);
        b.switch_to_block(end);
        b.ret(&[]);
    });
    assert!(crate::promote::promote_loops(&mut word, &mut None));
    check(&word, MemKind::I64);
}

#[test]
fn vector_arithmetic_respects_memory_dependencies_and_opt_in() {
    for (offset, packed, observer, expect) in [
        (0, true, false, 1),
        (32, true, false, 1),
        (-4, true, false, 0),
        (0, false, false, 0),
        (0, true, true, 0),
    ] {
        let f = lane_add(offset, packed, observer);
        let inputs = &[vec![8, 0], vec![13, 1], vec![40, u32::MAX as u64]];
        let out = optimized(&f, OptLevel::Speed, inputs);
        assert_eq!(
            count(&out, |d| matches!(
                d,
                InstData::VectorBinary {
                    op: VectorOp::I32x4Add,
                    ..
                }
            )),
            expect,
            "{out}"
        );
    }
}

#[test]
fn forwarding_keeps_loop_input_after_an_exit_reads_the_same_snapshot() {
    let source = build(&[I64, I32, I32, I64], &[I64], |b, a| {
        let (h, body, done, early) = (b.create_block(), b.create_block(), b.create_block(), b.create_block());
        let left = b.append_block_param(h, I32);
        b.store(MemKind::I64, a[0], a[3], 0);
        b.brif(a[1], early, &[], h, &[a[2]]);
        b.switch_to_block(early);
        let old = b.load(MemKind::I64, a[0], 0);
        b.ret(&[old]);
        b.switch_to_block(h);
        let value = b.load(MemKind::I64, a[0], 0);
        b.brif(left, body, &[], done, &[]);
        b.switch_to_block(body);
        let one = b.iconst(I64, 1);
        let next = b.binary(Iadd, value, one);
        b.store(MemKind::I64, a[0], next, 0);
        let one = b.iconst(I32, 1);
        let n = b.binary(Isub, left, one);
        b.jump(h, &[n]);
        b.switch_to_block(done);
        b.ret(&[value]);
    });
    for level in LEVELS {
        let mut f = source.clone();
        forward_loads(&mut f, &mut None, level);
        verify::verify(&f).unwrap();
        let remaining = match level {
            OptLevel::Fast => 2,
            OptLevel::Size => 1,
            OptLevel::Balanced | OptLevel::Speed => 0,
        };
        assert_eq!(count(&f, |i| matches!(i, InstData::Load { .. })), remaining, "{level:?}");
        for args in [[0, 0, 0, 25], [0, 0, 4, u64::MAX], [16, 1, 3, 5]] {
            assert_eq!(run(&f, &args), run(&source, &args));
        }
    }
}

#[test]
fn shared_memory_facts_keep_their_order_and_evict_only_the_oldest() {
    let fact = |n| Known {
        value: Value(n), addr: Value(0), offset: i64::from(n) * 8,
        kind: MemKind::I64, class: AliasClass::STACK, readonly: false,
    };
    let mut pool = Snapshots { limit: 4, spare: None };
    let mut original = Rc::default();
    for x in 0..4 {
        pool.push(&mut original, fact(x));
    }
    let mut next = original.clone();
    pool.push(&mut next, fact(4));
    assert!(next.iter().map(|e| e.value.0).eq(1..5));
    pool.recycle(next);
    let mut next = original.clone();
    let mut visits = Vec::new();
    pool.retain(&mut next, |e| {
        visits.push(e.value.0);
        e.value.0 % 2 == 0
    });
    assert_eq!(visits, [0, 1, 2, 3]);
    assert!(next.iter().map(|e| e.value.0).eq([0, 2]));
    assert!(original.iter().map(|e| e.value.0).eq(0..4));
}

#[test]
fn unchanged_writebacks_require_explicit_permission_and_exact_bits() {
    let slot = MemFlags::new(AliasClass::STACK).notrap();
    for level in LEVELS {
        for permit in [false, true] {
            let f = build(&[I64, I64], &[I64], |b, a| {
                let v = b.load_with(MemKind::I64, a[0], 8, slot);
                let eight = b.iconst(I64, 8);
                let addr = b.binary(Iadd, a[0], eight);
                let store = if permit { slot.writeback() } else { slot };
                b.store_with(MemKind::I64, addr, v, 0, store);
                b.store_with(MemKind::I64, a[0], a[1], 16, store);
                b.store_with(MemKind::I64, a[0], a[1], 16, store);
                b.ret(&[v]);
            });
            let out = optimized(&f, level, &[vec![8, 24], vec![16, 15]]);
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Store { .. })),
                if permit { 1 } else { 3 },
                "{out}"
            );
        }
        let f = build(&[I64, F64, F64, I32], &[], |b, a| {
            let wb = slot.writeback();
            b.store_with(MemKind::F64, a[0], a[1], 0, wb);
            b.store_with(MemKind::F64, a[0], a[1], 0, wb);
            b.trap_if(a[3], 10);
            b.store_with(MemKind::F64, a[0], a[2], 0, wb);
            b.ret(&[]);
        });
        let out = optimized(
            &f,
            level,
            &[
                vec![8, 0, (-0.0f64).to_bits(), 0],
                vec![8, (-0.0f64).to_bits(), 0, 1],
                vec![16, f64::NAN.to_bits(), f64::NAN.to_bits() + 1, 0],
            ],
        );
        assert_eq!(count(&out, |d| matches!(d, InstData::Store { .. })), 2);
    }
}

#[test]
fn private_tag_overwrites_stop_at_observations() {
    for barrier in 0..=3 {
        let f = build(&[I64, I32, I64], &[I32], |b, a| {
            let wb = MemFlags::new(AliasClass::STACK).writeback();
            let old = b.iconst(I32, 7);
            let new = b.iconst(I32, 2);
            b.store_with(MemKind::I32U8, a[0], old, 0, wb);
            b.store_with(MemKind::I64, a[0], a[2], 8, wb);
            let result = match barrier {
                1 => {
                    b.trap_if(a[1], 19);
                    a[1]
                }
                2 => b.load(MemKind::I32, a[0], 0),
                _ => a[1],
            };
            let flags = if barrier == 3 { MemFlags::DEFAULT } else { wb };
            b.store_with(MemKind::I32U8, a[0], new, 0, flags);
            b.ret(&[result]);
        });
        for level in LEVELS {
            let out = optimized(&f, level, &[vec![0, 0, 1], vec![16, 1, 80]]);
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Store { .. })),
                if barrier == 0 { 2 } else { 3 },
                "{out}"
            );
        }
    }
}

#[test]
fn load_versions_keep_unknown_and_high_alias_classes_across_joins() {
    for (load, store, loads) in [
        (AliasClass(63), AliasClass(62), 1),
        (AliasClass(63), AliasClass::FIELDS, 2),
        (AliasClass::FIELDS, AliasClass(63), 2),
        (AliasClass::UNKNOWN, AliasClass::STACK, 2),
        (AliasClass::STACK, AliasClass::UNKNOWN, 2),
    ] {
        let mut f = build(&[I64, I64, I32], &[I64], |b, a| {
            let (write, join) = (b.create_block(), b.create_block());
            let get = MemFlags::new(load);
            let before = b.load_with(MemKind::I64, a[0], 0, get);
            b.brif(a[2], write, &[], join, &[]);
            b.switch_to_block(write);
            b.store_with(MemKind::I64, a[1], a[0], 0, MemFlags::new(store));
            b.jump(join, &[]);
            b.switch_to_block(join);
            let after = b.load_with(MemKind::I64, a[0], 0, get);
            let both = b.binary(Iadd, before, after);
            b.ret(&[both]);
        });
        reload::reload(&mut f, &mut None);
        verify::verify(&f).unwrap();
        assert_eq!(count(&f, |i| matches!(i, InstData::Load { .. })), loads, "{load:?} {store:?}");
    }
}

#[test]
fn load_versions_separate_each_write_and_live_class_at_a_loop_header() {
    // At the header only class 63 changes. A different field is never written.
    let mut f = build(&[I64, I64, I32], &[I64], |b, a| {
        let (header, exit) = (b.create_block(), b.create_block());
        let fixed = MemFlags::new(AliasClass(62));
        let changing = MemFlags::new(AliasClass(63));
        let old = b.load_with(MemKind::I64, a[0], 0, fixed);
        let first = b.load_with(MemKind::I64, a[0], 8, changing);
        b.jump(header, &[]);
        b.switch_to_block(header);
        let unchanged = b.load_with(MemKind::I64, a[0], 0, fixed);
        let before = b.load_with(MemKind::I64, a[0], 8, changing);
        b.store_with(MemKind::I64, a[0], old, 8, changing);
        let middle = b.load_with(MemKind::I64, a[0], 8, changing);
        b.store_with(MemKind::I64, a[0], a[1], 8, changing);
        b.brif(a[2], header, &[], exit, &[]);
        b.switch_to_block(exit);
        let after = b.load_with(MemKind::I64, a[0], 8, changing);
        let left = b.binary(Iadd, first, before);
        let right = b.binary(Isub, middle, after);
        let both = b.binary(Iadd, left, right);
        let result = b.binary(Iadd, both, unchanged);
        b.ret(&[result]);
    });
    let original = f.clone();
    assert!(reload::reload(&mut f, &mut None));
    verify::verify(&f).unwrap();
    assert_eq!(count(&f, |i| matches!(i, InstData::Load { .. })), 3);
    for args in [[0, 7, 0], [24, 0, 0]] {
        assert_eq!(run(&f, &args), run(&original, &args));
    }
}

#[test]
fn aliasing_stores_cells_and_callbacks_invalidate_writebacks() {
    let slot = MemFlags::new(AliasClass::STACK);
    for level in LEVELS {
        for offset in [0, 4, 8, 16] {
            let mut f = build(&[I64, I32], &[], |b, a| {
                let x = b.load_with(MemKind::I64, a[0], 0, slot);
                b.store_with(MemKind::I32, a[0], a[1], offset, slot);
                b.store_with(MemKind::I64, a[0], x, 0, slot.writeback());
                b.ret(&[]);
            });
            f.set_cell(AliasClass::STACK, 16);
            let out = optimized(&f, level, &[vec![0, 4], vec![8, 300]]);
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Store { .. })),
                if offset < 16 { 2 } else { 1 }
            );
        }
        let mut f = build(&[I64], &[], |b, a| {
            let callee = b.func.import_function(Signature::new(vec![I64], vec![]), 0);
            let v = b.load_with(MemKind::I64, a[0], 0, slot);
            b.call_fn(callee, &[a[0]]);
            b.store_with(MemKind::I64, a[0], v, 0, slot.writeback());
            b.ret(&[]);
        });
        optimize_verified(&mut f, level, true).unwrap();
        assert_eq!(count(&f, |d| matches!(d, InstData::Store { .. })), 1);
    }
}

#[test]
fn adjusted_pointers_keep_their_own_cell_boundaries() {
    for shift in [-8, 0, 3, 8, 16] {
        for tag in [0, 16] {
            let mut f = build(&[I64, I32], &[I64], |b, a| {
                let delta = b.iconst(I64, shift);
                let slot = b.binary(Iadd, a[0], delta);
                let flags = MemFlags::new(AliasClass::STACK);
                let x = b.load_with(MemKind::I64, slot, 8, flags);
                b.store_with(MemKind::I32U8, slot, a[1], tag, flags);
                let y = b.load_with(MemKind::I64, slot, 8, flags);
                let sum = b.binary(Iadd, x, y);
                b.ret(&[sum]);
            });
            f.set_cell(AliasClass::STACK, 16);
            for level in LEVELS {
                let out = optimized(&f, level, &[vec![8, 0], vec![16, 345]]);
                let loads = count(&out, |d| matches!(d, InstData::Load { .. }));
                assert_eq!(
                    loads,
                    if tag == 0 { 2 } else { 1 },
                    "{level:?} {shift} {tag}"
                );
            }
        }
    }
}

#[test]
fn canonical_addresses_and_whole_cells_block_unsafe_forwarding() {
    for offset in [0, 4, 6, 8, 16] {
        for cell in [1, 16] {
            let mut f = build(&[I64, I64], &[I64], |b, a| {
                let flags = MemFlags::new(AliasClass::STACK);
                b.store_with(MemKind::I64, a[0], a[1], 0, flags);
                let delta = b.iconst(I64, offset);
                let addr = b.binary(Iadd, a[0], delta);
                let data = b.iconst(I32, -1);
                b.store_with(MemKind::I32, addr, data, 0, flags);
                let out = b.load_with(MemKind::I64, a[0], 0, flags);
                b.ret(&[out]);
            });
            f.set_cell(AliasClass::STACK, cell);
            let out = optimized(&f, OptLevel::Speed, &[vec![8, 0], vec![16, 345]]);
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Load { .. })),
                usize::from(offset < 8.max(cell as i64))
            );
        }
    }
    assert!(!memory::disjoint(
        I32,
        i32::MAX as i64,
        4,
        1,
        i32::MIN as i64,
        8
    ));
    assert!(!memory::disjoint(I64, i64::MAX, 8, 1, i64::MIN, 8));
    assert!(memory::disjoint(I64, -8, 8, 1, 0, 8));
}

/// A pointer is one address with what a mask or a sum leaves of it, whether it had the upper bits of a word
/// ([`Function::top`]) or not.
#[test]
fn upper_bits_of_a_word_do_not_tell_addresses_apart() {
    let top = 0xfffcu64;
    let mut f = build(&[I64, I64, I64], &[I64], |b, a| {
        let flags = MemFlags::new(AliasClass::STACK);
        let mask = b.iconst(I64, (1 << 48) - 1);
        let masked = b.binary(Band, a[0], mask);
        b.store_with(MemKind::I64, masked, a[1], 0, flags);
        b.store_with(MemKind::I64, a[0], a[2], 0, flags);
        let out = b.load_with(MemKind::I64, masked, 0, flags);
        b.ret(&[out]);
    });
    f.top = Some((48, top));
    let out = optimized(&f, OptLevel::Speed, &[vec![8, 1, 2], vec![16, 345, 7]]);
    assert_eq!(count(&out, |d| matches!(d, InstData::Load { .. })), 0);

    let f = {
        let mut f = build(&[I64, I64, I64], &[I64], |b, a| {
            let flags = MemFlags::new(AliasClass::STACK);
            let (mask, less) = (b.iconst(I64, (1 << 48) - 1), b.iconst(I64, ((top << 48) as i64).wrapping_neg()));
            let (masked, sum) = (b.binary(Band, a[0], mask), b.binary(Iadd, a[0], less));
            b.store_with(MemKind::I64, masked, a[1], 0, flags);
            b.store_with(MemKind::I64, sum, a[2], 0, flags);
            let out = b.load_with(MemKind::I64, masked, 0, flags);
            b.ret(&[out]);
        });
        f.top = Some((48, top));
        f
    };
    optimized(&f, OptLevel::Speed, &[vec![top << 48 | 8, 1, 2]]);
}

/// What a loop keeps in a register is read and written back at an address, never at the word that it was
/// taken from.
#[test]
fn memory_kept_over_a_loop_is_not_accessed_at_a_word() {
    let top = 0xfffcu64;
    for sum in [false, true] {
        let mut f = build(&[I64, I64], &[I64], |b, a| {
            let flags = MemFlags::new(AliasClass::STACK).notrap().writeback();
            let addr = if sum {
                let less = b.iconst(I64, ((top << 48) as i64).wrapping_neg());
                b.binary(Iadd, a[0], less)
            } else {
                let mask = b.iconst(I64, (1 << 48) - 1);
                b.binary(Band, a[0], mask)
            };
            let (head, body, end) = (b.create_block(), b.create_block(), b.create_block());
            let left = b.append_block_param(head, I64);
            b.jump(head, &[a[1]]);
            b.switch_to_block(head);
            let zero = b.iconst(I64, 0);
            let more = b.icmp(IntCC::Ne, left, zero);
            b.brif(more, body, &[], end, &[]);
            b.switch_to_block(body);
            let v = b.load_with(MemKind::I64, addr, 8, flags);
            let v = b.binary(Iadd, v, left);
            b.store_with(MemKind::I64, addr, v, 8, flags);
            let one = b.iconst(I64, 1);
            let less = b.binary(Isub, left, one);
            b.jump(head, &[less]);
            b.switch_to_block(end);
            let out = b.load_with(MemKind::I64, addr, 8, flags);
            b.ret(&[out]);
        });
        f.top = Some((48, top));
        all(&f, &[vec![top << 48 | 16, 0], vec![top << 48 | 16, 5]]);
    }
}

/// Nor is what a rare way reads itself because the usual one to the same place has it already.
#[test]
fn memory_read_on_a_rare_way_is_not_accessed_at_a_word() {
    let top = 0xfffcu64;
    for sum in [false, true] {
        let mut f = build(&[I64, I32, I64], &[I64], |b, a| {
            let flags = MemFlags::new(AliasClass::STACK);
            let addr = if sum {
                let less = b.iconst(I64, ((top << 48) as i64).wrapping_neg());
                b.binary(Iadd, a[0], less)
            } else {
                let mask = b.iconst(I64, (1 << 48) - 1);
                b.binary(Band, a[0], mask)
            };
            let (usual, rare, join) = (b.create_block(), b.create_block(), b.create_block());
            b.brif(a[1], usual, &[], rare, &[]);
            b.switch_to_block(usual);
            b.store_with(MemKind::I64, addr, a[2], 8, flags);
            b.jump(join, &[]);
            b.switch_to_block(rare);
            b.mark_cold();
            b.store_with(MemKind::I64, addr, a[2], 24, flags);
            b.jump(join, &[]);
            b.switch_to_block(join);
            let out = b.load_with(MemKind::I64, addr, 8, flags);
            b.ret(&[out]);
        });
        f.top = Some((48, top));
        all(&f, &[vec![top << 48 | 16, 1, 7], vec![top << 48 | 16, 0, 7]]);
    }
}

#[test]
fn private_fields_become_ssa_across_merges_and_loops() {
    let f = build(&[I64, I32, I32], &[I32], |b, a| {
        let left = b.create_block();
        let right = b.create_block();
        let header = b.create_block();
        let body = b.create_block();
        let end = b.create_block();
        let remaining = b.append_block_param(header, I32);
        let one = b.iconst(I32, 1);
        let scratch = MemFlags::DEFAULT.scratch();
        b.brif(a[1], left, &[], right, &[]);
        b.switch_to_block(left);
        b.store_with(MemKind::I32, a[0], a[1], 0, scratch);
        b.jump(header, &[a[2]]);
        b.switch_to_block(right);
        b.store_with(MemKind::I32, a[0], one, 0, scratch);
        b.jump(header, &[a[2]]);
        b.switch_to_block(header);
        let x = b.load(MemKind::I32, a[0], 0);
        b.brif(remaining, body, &[], end, &[]);
        b.switch_to_block(body);
        let next = b.binary(Iadd, x, one);
        b.store_with(MemKind::I32, a[0], next, 0, scratch);
        let n = b.binary(Isub, remaining, one);
        b.jump(header, &[n]);
        b.switch_to_block(end);
        b.store(MemKind::I32, a[0], x, 12);
        b.ret(&[x]);
    });
    for level in LEVELS {
        let mut out = f.clone();
        optimize_with_level(&mut out, level);
        verify::verify(&out).unwrap();
        for args in [[0, 0, 0], [0, 9, 0], [0, 0, 10], [0, 23, 42]] {
            let (want, before) = run(&f, &args);
            let (got, after) = run(&out, &args);
            assert_eq!(want, got);
            assert_eq!(before[4..], after[4..]);
        }
        let accesses = count(&out, |d| {
            matches!(
                d,
                InstData::Store { offset: 0, .. } | InstData::Load { offset: 0, .. }
            )
        });
        assert_eq!(
            accesses == 0,
            matches!(level, OptLevel::Speed | OptLevel::Size)
        );
    }
}

#[test]
fn scratch_escape_partial_overlap_and_uninitialized_paths_preserve_memory() {
    for case in 0..4 {
        let f = build(&[I64, I32], &[I64], |b, a| {
            let write = b.create_block();
            let join = b.create_block();
            b.brif(a[1], write, &[], join, &[]);
            b.switch_to_block(write);
            let nine = b.iconst(I64, 9);
            b.store_with(MemKind::I64, a[0], nine, 0, MemFlags::DEFAULT.scratch());
            b.jump(join, &[]);
            b.switch_to_block(join);
            let result = match case {
                0 => a[0],
                1 => b.load(MemKind::I64, a[0], 4),
                2 => b.load(MemKind::I64, a[0], 0),
                _ => {
                    b.store(MemKind::I64, a[0], a[0], 16);
                    nine
                }
            };
            b.ret(&[result]);
        });
        let out = optimized(&f, OptLevel::Speed, &[vec![16, 0], vec![8, 1]]);
        assert!(count(&out, |d| matches!(d, InstData::Store { offset: 0, .. })) > 0);
    }
}

#[test]
fn forward_join_values_without_losing_visible_stores() {
    // Check an early load, a potentially overlapping clobber in the join,
    // a missing predecessor value, and a second read of the same field.
    for case in 0..3 {
        let f = build(&[I64, I64, I32, I32], &[I32], |b, a| {
            let left = b.create_block();
            let right = b.create_block();
            let join = b.create_block();
            b.brif(a[2], left, &[], right, &[]);
            b.switch_to_block(left);
            b.store(MemKind::I32, a[0], a[2], 0);
            b.jump(join, &[]);
            b.switch_to_block(right);
            if case != 2 {
                b.store(MemKind::I32, a[0], a[3], 0);
            }
            b.jump(join, &[]);
            b.switch_to_block(join);
            if case == 1 {
                b.store(MemKind::I32, a[1], a[3], 0);
            }
            let x = b.load(MemKind::I32, a[0], 0);
            let y = b.load(MemKind::I32, a[0], 0);
            let total = b.binary(Iadd, x, y);
            b.ret(&[total]);
        });
        let inputs = &[vec![8, 8, 0, 3], vec![8, 10, 1, 23], vec![8, 16, 2, 1]];
        all(&f, inputs);
        let speed = optimized(&f, OptLevel::Speed, inputs);
        assert_eq!(
            count(&speed, |d| matches!(d, InstData::Load { .. })),
            usize::from(case != 0),
            "{speed}"
        );
    }
}

#[test]
fn pointers_exposed_to_helpers_are_not_scratch() {
    let mut f = build(&[I64, I32], &[], |b, a| {
        let callee = b.func.import_function(Signature::new(vec![I64], vec![]), 0);
        b.store_with(MemKind::I32, a[0], a[1], 0, MemFlags::DEFAULT.scratch());
        b.call_fn(callee, &[a[0]]);
        b.ret(&[]);
    });
    optimize_verified(&mut f, OptLevel::Speed, true).unwrap();
    assert_eq!(count(&f, |i| matches!(i, InstData::Store { .. })), 1);
}

#[test]
fn float_counters_keep_early_exits_zero_trips_and_boundary_values() {
    let lo = f64::from(i32::MIN);
    let hi = f64::from(i32::MAX);
    for (first, delta, bound, cc, eligible) in [
        (-5., 3., 12., FloatCC::Lt, true),
        (15., -4., -12., FloatCC::Ge, true),
        (hi - 3., 1., hi, FloatCC::Lt, true),
        (hi - 1., 1., hi, FloatCC::Le, false),
        (lo + 2., -1., lo, FloatCC::Gt, true),
        (lo + 1., -2., lo, FloatCC::Gt, false),
        (7., 2., 4., FloatCC::Lt, true),
        (-0., 1., 0., FloatCC::Lt, false),
        (0., 0.5, 6., FloatCC::Lt, false),
        (1., 2., 8.5, FloatCC::Le, false),
        (f64::NAN, 1., 10., FloatCC::Lt, false),
        (0., 1., f64::NAN, FloatCC::Lt, false),
    ] {
        let f = build(&[I32], &[F64], |b, a| {
            let [header, check, latch, exit] = std::array::from_fn(|_| b.create_block());
            let i = b.append_block_param(header, F64);
            let start = b.f64const(first);
            let limit = b.f64const(bound);
            let step = b.f64const(delta);
            b.jump(header, &[start]);
            b.switch_to_block(header);
            let more = b.fcmp(cc, i, limit);
            b.brif(more, check, &[], exit, &[]);
            b.switch_to_block(check);
            b.brif(a[0], exit, &[], latch, &[]);
            b.switch_to_block(latch);
            let next = b.binary(Fadd, i, step);
            b.jump(header, &[next]);
            b.switch_to_block(exit);
            b.ret(&[i]);
        });
        let cfg = Cfg::new(&f);
        let mut narrowed = f.clone();
        assert_eq!(narrow_float_counters(&mut narrowed, &cfg), eligible, "{f}");
        verify::verify(&narrowed).unwrap();
        for flag in [0, 1] {
            assert_eq!(run(&f, &[flag]), run(&narrowed, &[flag]), "{narrowed}");
        }
        all(&f, &[vec![0], vec![1]]);
    }
}

#[test]
fn private_word_calls_keep_the_sign_and_the_width_of_every_column() {
    struct Callee(Function);
    impl interp::Env for Callee {
        fn load(&mut self, _: u64, _: u32) -> u64 { unreachable!() }
        fn store(&mut self, _: u64, _: u32, _: u64) { unreachable!() }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        fn call(&mut self, f: &ExtFunc, sig: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            assert_eq!(f.id, 7);
            assert_eq!(sig, &self.0.sig);
            run(&self.0, args).0
        }
    }
    let mut callee = build(&[F64, F64], &[F64, F64, F64], |b, a| {
        let word = b.convert(ConvOp::ToInt32Modulo, I32, a[0]);
        let signed = b.convert(ConvOp::FromSint, F64, word);
        let unsigned = b.convert(ConvOp::FromUint, F64, word);
        b.ret(&[signed, unsigned, a[1]]);
    });
    let mut caller = build(&[F64, F64], &[F64, F64, F64], |b, a| {
        let target = b.func.import_function(callee.sig.clone(), 7);
        b.func.import_function(callee.sig.clone(), 8);
        let first = b.call_fn(target, a);
        let second = b.call_fn(target, &[first[1], first[2]]);
        b.ret(&[second[0], first[1], second[2]]);
    });
    let original = caller.clone();
    let mut before = Callee(callee.clone());
    let mut calls = WordCalls::default();
    calls.specialize(7, &mut callee);
    calls.adapt(&mut caller).unwrap();
    assert_eq!(callee.sig, Signature::new(vec![I32, F64], vec![I32, I32, F64]));
    assert_eq!(caller.sigs[caller.funcs[1].sig.index()], before.0.sig);
    verify::verify(&callee).unwrap();
    verify::verify(&caller).unwrap();
    let mut after = Callee(callee);
    for x in [-0., -1.5, 2147483648., 4294967295., 9007199254740992., f64::NAN] {
        let args = [x.to_bits(), (-0.0f64).to_bits()];
        assert_eq!(interp::run(&original, &mut before, &args), interp::run(&caller, &mut after, &args));
    }
}

#[test]
fn one_exit_with_minus_zero_or_a_wide_return_keeps_the_double() {
    for x in [-0., -1.25, 4294967295.] {
        let mut f = build(&[I32], &[F64], |b, a| {
            let [left, right] = [(); 2].map(|_| b.create_block());
            b.brif(a[0], left, &[], right, &[]);
            b.switch_to_block(left);
            let signed = b.convert(ConvOp::FromSint, F64, a[0]);
            b.ret(&[signed]);
            b.switch_to_block(right);
            let v = b.f64const(x);
            b.ret(&[v]);
        });
        WordCalls::default().specialize(0, &mut f);
        assert_eq!(f.sig.results, [F64]);
        verify::verify(&f).unwrap();
    }
}

#[test]
fn a_low_word_use_does_not_change_a_wide_reader_or_round_a_product_early() {
    for (scale, exact) in [(31., true), (2097152., true), (4194305., false), (0.25, false)] {
        let f = build(&[I32, I32], &[F64, I32], |b, a| {
            let x = b.convert(ConvOp::FromSint, F64, a[0]);
            let y = b.convert(ConvOp::FromUint, F64, a[1]);
            let k = b.f64const(scale);
            let product = b.binary(Fmul, x, k);
            let sum = b.binary(Fadd, product, y);
            let low = b.convert(ConvOp::ToInt32Modulo, I32, sum);
            b.ret(&[sum, low]);
        });
        let mut out = f.clone();
        lower_word_uses(&mut out, Cfg::new(&f));
        verify::verify(&out).unwrap();
        assert_eq!(count(&out, |i| matches!(i, InstData::Binary { op: Imul, .. })), usize::from(exact), "{out}");
        for x in [0, 7, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff] {
            for y in [0, 1, 0xffff_ffff] { assert_eq!(run(&f, &[x, y]), run(&out, &[x, y]), "{out}"); }
        }
    }
}

#[test]
fn only_the_floating_arm_of_a_mixed_element_read_needs_a_round_trip() {
    let f = build(&[I32, I32, I32, F64], &[I32, F64], |b, a| {
        let [head, ints, other, uints, floats, join, exit] = std::array::from_fn(|_| b.create_block());
        let acc = b.append_block_param(head, I32);
        let more = b.append_block_param(head, I32);
        let v = b.append_block_param(join, F64);
        let one = b.iconst(I32, 1);
        let zero = b.iconst(I32, 0);
        b.jump(head, &[a[2], one]);
        b.switch_to_block(head);
        b.brif(a[0], ints, &[], other, &[]);
        b.switch_to_block(ints);
        let s = b.convert(ConvOp::FromSint, F64, a[2]);
        b.jump(join, &[s]);
        b.switch_to_block(other);
        b.brif(a[1], uints, &[], floats, &[]);
        b.switch_to_block(uints);
        let u = b.convert(ConvOp::FromUint, F64, a[2]);
        b.jump(join, &[u]);
        b.switch_to_block(floats);
        b.jump(join, &[a[3]]);
        b.switch_to_block(join);
        let x = b.convert(ConvOp::FromSint, F64, acc);
        let sum = b.binary(Fadd, x, v);
        let low = b.convert(ConvOp::ToInt32Modulo, I32, sum);
        b.brif(more, head, &[low, zero], exit, &[]);
        b.switch_to_block(exit);
        b.ret(&[low, v]);
    });
    let mut out = f.clone();
    lower_word_uses(&mut out, Cfg::new(&f));
    verify::verify(&out).unwrap();
    assert_eq!(count(&out, |i| matches!(i, InstData::Convert { op: ConvOp::ToSintAny, .. })), 1);
    assert!(out.blocks[5].insts.iter().any(|&i| matches!(out.inst(i), InstData::FloatCmp { .. })));
    for (a, b) in [(0, 0), (1, 0), (0, 1)] {
        for n in [-0., -1.5, 1., 4294967295., f64::NAN] {
            let args = [a, b, 0xffff_ffff, n.to_bits()];
            assert_eq!(run(&f, &args), run(&out, &args));
        }
    }
}

#[test]
fn a_fractional_term_falls_back_to_the_original_sum() {
    let f = build(&[I32, F64], &[I32], |b, a| {
        let [header, done] = std::array::from_fn(|_| b.create_block());
        let word = b.append_block_param(header, I32);
        let more = b.append_block_param(header, I32);
        let one = b.iconst(I32, 1);
        let zero = b.iconst(I32, 0);
        b.jump(header, &[a[0], one]);
        b.switch_to_block(header);
        let x = b.convert(ConvOp::FromSint, F64, word);
        let sum = b.binary(Fadd, x, a[1]);
        let low = b.convert(ConvOp::ToInt32Modulo, I32, sum);
        b.brif(more, header, &[low, zero], done, &[]);
        b.switch_to_block(done);
        b.ret(&[low]);
    });
    let mut out = f.clone();
    lower_word_uses(&mut out, Cfg::new(&f));
    verify::verify(&out).unwrap();
    assert!(out.layout.len() > f.layout.len());
    for term in [-0., -0.75, 0.125, -2147483648., 2147483648., 4294967295., 9007199254740992., f64::NAN, f64::INFINITY] {
        for word in [0, 1, 0x8000_0000, 0xffff_ffff] {
            let a = [word, term.to_bits()];
            assert_eq!(run(&f, &a), run(&out, &a), "{out}");
        }
    }
}

#[test]
fn a_mixed_join_can_take_the_low_word_on_the_incoming_edge_only() {
    for keep in [false, true] {
        let f = build(&[I32, I32, F64], &[I32, F64], |b, a| {
            let [join, through] = [(); 2].map(|_| b.create_block());
            let both = b.append_block_param(join, F64);
            let value = b.append_block_param(through, F64);
            let exact = b.convert(ConvOp::FromUint, F64, a[1]);
            b.brif(a[0], join, &[exact], join, &[a[2]]);
            b.switch_to_block(join);
            b.jump(through, &[both]);
            b.switch_to_block(through);
            let bits = b.convert(ConvOp::ToInt32Modulo, I32, value);
            b.ret(&[bits, if keep { value } else { a[2] }]);
        });
        let mut out = f.clone();
        assert_eq!(narrow_params(&mut out), !keep);
        verify::verify(&out).unwrap();
        for flag in [0, 1] {
            for x in [-0., -3.25, 4294967297., f64::INFINITY, f64::NAN] {
                let args = [flag, u32::MAX as u64, x.to_bits()];
                assert_eq!(run(&f, &args), run(&out, &args));
            }
        }
    }
}

#[test]
fn joined_arithmetic_keeps_exact_width_and_the_sign_of_zero() {
    for (op, k, ty) in [
        (Fadd, 1., I64), (Fsub, -9., I64), (Fmul, 31., I64), (Fmul, -1., F64), (Fmul, 0., F64),
        (Fmul, 4194305., F64), (Fadd, -0., F64), (Fadd, 0.25, F64),
    ] {
        let f = build(&[I32, I32], &[F64], |b, a| {
            let join = b.create_block();
            let v = b.append_block_param(join, F64);
            let x = b.convert(ConvOp::FromSint, F64, a[1]);
            let k = b.f64const(k);
            let n = b.binary(op, x, k);
            b.brif(a[0], join, &[n], join, &[x]);
            b.switch_to_block(join);
            b.ret(&[v]);
        });
        let mut out = f.clone();
        lower_word_uses(&mut out, Cfg::new(&f));
        verify::verify(&out).unwrap();
        assert_eq!(out.value_type(out.blocks[1].params[0]), ty, "{out}");
        for flag in [0, 1] {
            for n in [0, 1, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff] {
                assert_eq!(run(&f, &[flag, n]), run(&out, &[flag, n]));
            }
        }
    }
}

#[test]
fn joined_words_keep_the_sign_of_each_definition() {
    for (seed, unsigned, expected) in [
        (17., false, I32), (17., true, I32), (-1., true, I64),
        (4294967295., false, I64), (-0., false, F64), (0.25, true, F64), (f64::NAN, false, F64),
        (9007199254740992., false, I64), (-9007199254740992., true, I64), (9007199254740994., false, F64),
    ] {
        let f = build(&[I32, I32], &[F64], |b, a| {
            let [header, latch, done] = std::array::from_fn(|_| b.create_block());
            let value = b.append_block_param(header, F64);
            let left = b.append_block_param(header, I32);
            let first = b.f64const(seed);
            b.jump(header, &[first, a[0]]);
            b.switch_to_block(header);
            b.brif(left, latch, &[], done, &[]);
            b.switch_to_block(latch);
            let next = b.convert(if unsigned { ConvOp::FromUint } else { ConvOp::FromSint }, F64, a[1]);
            let zero = b.iconst(I32, 0);
            b.jump(header, &[next, zero]);
            b.switch_to_block(done);
            b.ret(&[value]);
        });
        let mut out = f.clone();
        assert_eq!(narrow_params(&mut out), expected != F64);
        verify::verify(&out).unwrap();
        assert_eq!(out.value_type(out.blocks[1].params[usize::from(expected != F64)]), expected);
        for flag in [0, 1] {
            for word in [0, 1 << 31, u32::MAX as u64] {
                assert_eq!(run(&f, &[flag, word]), run(&out, &[flag, word]), "{out}");
            }
        }
    }
}

#[test]
fn mutually_forwarded_numbers_agree_on_all_entries() {
    for seed in [42., 0.125] {
        let f = build(&[I32], &[F64], |b, a| {
            let [header, latch, done] = std::array::from_fn(|_| b.create_block());
            let x = b.append_block_param(header, F64);
            let y = b.append_block_param(header, F64);
            let left = b.append_block_param(header, I32);
            let first = b.f64const(seed);
            let second = b.f64const(-5.);
            b.jump(header, &[first, second, a[0]]);
            b.switch_to_block(header);
            b.brif(left, latch, &[], done, &[]);
            b.switch_to_block(latch);
            let one = b.iconst(I32, 1);
            let less = b.binary(Isub, left, one);
            b.jump(header, &[y, x, less]);
            b.switch_to_block(done);
            b.ret(&[x]);
        });
        let mut out = f.clone();
        assert_eq!(narrow_params(&mut out), seed == 42.);
        verify::verify(&out).unwrap();
        for n in 0..4 { assert_eq!(run(&f, &[n]), run(&out, &[n])); }
    }
}

#[test]
fn a_count_used_in_a_word_sum_and_as_a_double_can_stay_signed() {
    let f = build(&[I32, I32], &[F64, I32], |b, a| {
        let [head, body, exit] = std::array::from_fn(|_| b.create_block());
        let i = b.append_block_param(head, F64);
        let sum = b.append_block_param(head, I32);
        let start = b.convert(ConvOp::FromSint, F64, a[0]);
        let stop = b.convert(ConvOp::FromSint, F64, a[1]);
        b.jump(head, &[start, a[0]]);
        b.switch_to_block(head);
        let more = b.fcmp(FloatCC::Lt, i, stop);
        b.brif(more, body, &[], exit, &[]);
        b.switch_to_block(body);
        let one = b.f64const(1.);
        let n = b.binary(Fadd, i, one);
        let total = b.convert(ConvOp::FromSint, F64, sum);
        let add = b.binary(Fadd, total, i);
        let word = b.convert(ConvOp::ToInt32Modulo, I32, add);
        b.jump(head, &[n, word]);
        b.switch_to_block(exit);
        b.ret(&[i, sum]);
    });
    let mut out = f.clone();
    let cfg = Cfg::new(&out);
    assert!(narrow_float_counters(&mut out, &cfg));
    lower_word_uses(&mut out, cfg);
    verify::verify(&out).unwrap();
    assert_eq!(count(&out, |i| matches!(i, InstData::Convert { op: ConvOp::ToInt32Modulo, .. })), 0);
    for args in [[0, 7], [8, 1], [2147483640, 2147483647], [2147483648, 2147483655]] {
        assert_eq!(run(&f, &args), run(&out, &args));
    }
}

#[test]
fn dynamic_length_and_checked_index_prove_a_wide_counter() {
    let f = build(&[I32, F64], &[F64], |b, a| {
        let [head, body, exit] = std::array::from_fn(|_| b.create_block());
        let i = b.append_block_param(head, F64);
        let n = b.convert(ConvOp::Uext, I64, a[0]);
        b.jump(head, &[a[1]]);
        b.switch_to_block(head);
        let index = b.index_from_f64(i, I64, exit);
        b.guard_in_bounds(index, n, exit);
        b.jump(body, &[]);
        b.switch_to_block(body);
        let one = b.f64const(1.);
        let next = b.binary(Fadd, i, one);
        b.jump(head, &[next]);
        b.switch_to_block(exit);
        b.ret(&[i]);
    });
    let mut out = f.clone();
    lower_word_uses(&mut out, Cfg::new(&f));
    verify::verify(&out).unwrap();
    assert!(out.blocks[1].params.iter().any(|&v| out.value_type(v) == I64), "{out}");
    for (n, start) in [(0, -0.0f64), (4, -0.), (4, 1.5), (9, f64::NAN), (u32::MAX, 4294967292.)] {
        let args = [u64::from(n), start.to_bits()];
        assert_eq!(run(&f, &args), run(&out, &args));
    }
}

#[test]
fn float_counters_can_use_widened_integers_with_strict_unit_steps() {
    for (delta, cc, eligible) in [
        (1., FloatCC::Lt, true),
        (1., FloatCC::Le, false),
        (2., FloatCC::Lt, false),
        (-1., FloatCC::Gt, true),
        (-1., FloatCC::Ge, false),
        (-2., FloatCC::Gt, false),
    ] {
        let f = build(&[I32, I32], &[F64], |b, a| {
            let [header, latch, exit] = std::array::from_fn(|_| b.create_block());
            let i = b.append_block_param(header, F64);
            let initial = b.convert(ConvOp::FromSint, F64, a[0]);
            let bound = b.convert(ConvOp::FromSint, F64, a[1]);
            let step = b.f64const(delta);
            b.jump(header, &[initial]);
            b.switch_to_block(header);
            let more = b.fcmp(cc, i, bound);
            b.brif(more, latch, &[], exit, &[]);
            b.switch_to_block(latch);
            let next = b.binary(Fadd, step, i);
            b.jump(header, &[next]);
            b.switch_to_block(exit);
            b.ret(&[i]);
        });
        let mut out = f.clone();
        assert_eq!(narrow_float_counters(&mut out, &Cfg::new(&f)), eligible);
        verify::verify(&out).unwrap();
        let hi = i32::MAX as u64;
        let lo = i32::MIN as u32 as u64;
        let inputs = [vec![hi - 3, hi], vec![lo + 2, lo], vec![3, 5], vec![7, 0]];
        for args in &inputs {
            assert_eq!(run(&out, args), run(&f, args));
        }
        all(&f, &inputs);
    }
}

#[test]
fn float_counters_can_feed_an_exit_phi_through_a_reversed_guard() {
    let f = build(&[I32], &[F64], |b, a| {
        let [header, latch, exit] = std::array::from_fn(|_| b.create_block());
        let i = b.append_block_param(header, F64);
        let out = b.append_block_param(exit, F64);
        let first = b.f64const(11.);
        let limit = b.f64const(-2.);
        let stride = b.f64const(3.);
        b.brif(a[0], header, &[first], exit, &[limit]);
        b.switch_to_block(header);
        let done = b.fcmp(FloatCC::Ge, limit, i);
        b.brif(done, exit, &[i], latch, &[]);
        b.switch_to_block(latch);
        let next = b.binary(Fsub, i, stride);
        b.jump(header, &[next]);
        b.switch_to_block(exit);
        b.ret(&[out]);
    });
    let mut out = f.clone();
    assert!(narrow_float_counters(&mut out, &Cfg::new(&f)));
    verify::verify(&out).unwrap();
    for arg in [0, 1] {
        assert_eq!(run(&out, &[arg]), run(&f, &[arg]));
    }
    all(&f, &[vec![0], vec![1]]);
}

#[test]
fn float_counters_require_a_bound_on_every_path_back_to_the_header() {
    let f = build(&[I32], &[F64], |b, a| {
        let [header, check, latch, exit] = std::array::from_fn(|_| b.create_block());
        let i = b.append_block_param(header, F64);
        let start = b.f64const(0.);
        let one = b.f64const(1.);
        let limit = b.f64const(5.);
        b.jump(header, &[start]);
        b.switch_to_block(header);
        b.brif(a[0], check, &[], latch, &[]);
        b.switch_to_block(check);
        let stop = b.fcmp(FloatCC::Le, limit, i);
        b.brif(stop, exit, &[], latch, &[]);
        b.switch_to_block(latch);
        let next = b.binary(Fadd, i, one);
        b.jump(header, &[next]);
        b.switch_to_block(exit);
        b.ret(&[i]);
    });
    let mut out = f.clone();
    assert!(!narrow_float_counters(&mut out, &Cfg::new(&f)));
    all(&f, &[vec![1]]);
}

#[test]
fn skip_induction_for_different_values_on_parallel_backedges() {
    let f = build(&[I32], &[I32], |b, a| {
        let header = b.create_block();
        let latch = b.create_block();
        let end = b.create_block();
        let iv = b.append_block_param(header, I32);
        let zero = b.iconst(I32, 0);
        let one = b.iconst(I32, 1);
        let two = b.iconst(I32, 2);
        let n = b.iconst(I32, 31);
        let scale = b.iconst(I32, 13);
        b.jump(header, &[zero]);
        b.switch_to_block(header);
        let more = b.icmp(IntCC::Ult, iv, n);
        b.brif(more, latch, &[], end, &[]);
        b.switch_to_block(latch);
        let next = b.binary(Iadd, iv, one);
        let alt = b.binary(Iadd, iv, two);
        b.brif(a[0], header, &[next], header, &[alt]);
        b.switch_to_block(end);
        let result = b.binary(Imul, iv, scale);
        b.ret(&[result]);
    });
    let cfg = Cfg::new(&f);
    let lp = &cfg.natural_loops()[0];
    assert!(induction::Edges::new(&f, &cfg, lp.header).is_none());
    all(&f, &[vec![0], vec![1]]);
}

#[test]
fn signed_induction_may_wrap_past_the_limit() {
    let f = build(&[], &[I32], |b, _| {
        let header = b.create_block();
        let body = b.create_block();
        let exit = b.create_block();
        let i = b.append_block_param(header, I32);
        let start = b.iconst(I32, i32::MAX as i64 - 1);
        let limit = b.iconst(I32, i32::MAX as i64);
        let step = b.iconst(I32, 2);
        b.jump(header, &[start]);
        b.switch_to_block(header);
        let more = b.icmp(IntCC::Slt, i, limit);
        b.brif(more, body, &[], exit, &[]);
        b.switch_to_block(body);
        let oob = b.icmp(IntCC::Uge, i, limit);
        b.trap_if(oob, 42);
        let next = b.binary(Iadd, i, step);
        b.jump(header, &[next]);
        b.switch_to_block(exit);
        b.ret(&[i]);
    });
    assert_eq!(run(&f, &[]).0, Err(42));
    all(&f, &[vec![]]);
}

#[test]
fn explicit_slow_paths_follow_the_normal_return_in_acyclic_code() {
    let f = build(&[I32, I64], &[I64], |b, a| {
        let slow = b.create_block();
        let rare = b.create_block();
        let fast = b.create_block();
        let five = b.iconst(I64, 5);
        let plus = b.binary(Iadd, a[1], five);
        b.brif(a[0], slow, &[], fast, &[]);
        b.switch_to_block(slow);
        b.mark_cold();
        b.jump(rare, &[]);
        b.switch_to_block(rare);
        b.ret(&[plus]);
        b.switch_to_block(fast);
        b.ret(&[a[1]]);
    });
    let native = crate::cfg::native_layout(&f, &Cfg::new(&f));
    assert_eq!(native.order, [Block(0), Block(3), Block(1), Block(2)]);
    assert_eq!(native.rare, [false, true, true, false]);
    let out = optimized(&f, OptLevel::Balanced, &[vec![0, 12], vec![1, 12]]);
    assert!(!out.blocks[out.entry().index()]
        .insts
        .iter()
        .any(|&i| matches!(out.inst(i), InstData::Binary { op: Iadd, .. })));
}

#[test]
fn a_loop_on_a_cold_path_has_usual_and_rare_ways_of_its_own() {
    // 0 returns (1), or goes by the cold 2 around the loop 3, 4, 6. Its rare part is 5, and it leaves for 7.
    let f = build(&[I32, I32], &[I32], |b, a| {
        let blocks: Vec<Block> = (1..8).map(|_| b.create_block()).collect();
        let [quick, enter, header, usual, odd, latch, left] = blocks[..] else { unreachable!() };
        let (i, one, zero) = (b.append_block_param(header, I32), b.iconst(I32, 1), b.iconst(I32, 0));
        b.brif(a[0], enter, &[], quick, &[]);
        b.switch_to_block(quick);
        b.ret(&[one]);
        b.switch_to_block(enter);
        b.mark_cold();
        b.jump(header, &[zero]);
        b.switch_to_block(header);
        let there = b.icmp(IntCC::Eq, i, a[1]);
        b.brif(there, left, &[], usual, &[]);
        b.switch_to_block(usual);
        let odd_one = b.binary(Band, i, one);
        b.brif(odd_one, odd, &[], latch, &[]);
        b.switch_to_block(odd);
        b.mark_cold();
        b.jump(latch, &[]);
        b.switch_to_block(latch);
        let next = b.binary(Iadd, i, one);
        b.jump(header, &[next]);
        b.switch_to_block(left);
        b.ret(&[i]);
    });
    let cfg = Cfg::new(&f);
    let native = crate::cfg::native_layout(&f, &cfg);
    assert_eq!(native.rare, [false, false, true, false, false, true, false, true]);
    assert_eq!(native.apart, [false, false, false, true, false, false, false, false]);
    // What is rare for the whole function comes last.
    let at = |b: u32| native.order.iter().position(|&o| o == Block(b)).unwrap();
    assert!(at(1) < at(3) && [3, 4, 6].iter().all(|&b| at(b) < at(2) && at(b) < at(5)), "{:?}", native.order);
    assert!(native.rarely(&cfg, Block(0), Block(2)) && !native.rarely(&cfg, Block(6), Block(3)));
    all(&f, &[vec![0, 3], vec![1, 0], vec![1, 9]]);
}

#[test]
fn a_copy_that_is_tried_second_is_a_way_as_good_as_any() {
    // Two rare-looking ways and no other: 1 is the code itself, with a rare part (3), and 2 is a real one.
    let mut f = build(&[I32, I32], &[I32], |b, a| {
        let [copy, slow, rare, done] = [(); 4].map(|_| b.create_block());
        let one = b.iconst(I32, 1);
        b.brif(a[0], copy, &[], slow, &[]);
        b.switch_to_block(copy);
        b.brif(a[1], rare, &[], done, &[]);
        b.switch_to_block(slow);
        b.mark_cold();
        b.ret(&[one]);
        b.switch_to_block(rare);
        b.mark_cold();
        b.jump(done, &[]);
        b.switch_to_block(done);
        b.ret(&[a[1]]);
    });
    for b in [1, 3, 4] {
        f.blocks[b].come_second();
    }
    // What was cold for another reason stays so.
    assert_eq!([1, 2, 3, 4].map(|b| f.blocks[b].second), [1, 0, 0, 1]);
    let cfg = Cfg::new(&f);
    crate::cfg::warm_only_ways(&mut f, &cfg);
    assert_eq!([1, 2, 3, 4].map(|b| f.blocks[b].cold), [false, true, true, false]);
}

#[test]
fn shared_loop_placement_rotates_a_header_and_its_private_test() {
    let f = build(&[I32], &[I32], |b, a| {
        let header = b.create_block();
        let test = b.create_block();
        let body = b.create_block();
        let done = b.create_block();
        let i = b.append_block_param(header, I32);
        let one = b.iconst(I32, 1);
        let zero = b.iconst(I32, 0);
        b.jump(header, &[zero]);
        b.switch_to_block(header);
        b.jump(test, &[]);
        b.switch_to_block(test);
        let cond = b.icmp(IntCC::Ult, i, a[0]);
        b.brif(cond, body, &[], done, &[]);
        b.switch_to_block(body);
        let n = b.binary(Iadd, i, one);
        b.jump(header, &[n]);
        b.switch_to_block(done);
        b.ret(&[i]);
    });
    let cfg = Cfg::new(&f);
    let order = crate::cfg::native_layout(&f, &cfg).order;
    assert_eq!(order, [Block(0), Block(3), Block(1), Block(2), Block(4)]);
    assert_eq!(
        crate::cfg::cold_blocks(&f, &cfg, &order),
        [false, false, false, false, true]
    );
    all(&f, &[vec![0], vec![11]]);
}

#[test]
fn forward_values_and_convert_integer_diamonds_without_changing_nonzero_truth() {
    for work in [false, true] {
        let f = build(&[I32, I64, I64], &[I64], |b, a| {
            let yes = b.create_block();
            let no = b.create_block();
            let join = b.create_block();
            let val = b.append_block_param(join, I64);
            b.brif(a[0], yes, &[], no, &[]);
            b.switch_to_block(yes);
            let x = if work {
                b.binary(Iadd, a[1], a[2])
            } else {
                a[1]
            };
            b.jump(join, &[x]);
            b.switch_to_block(no);
            let y = if work {
                b.binary(Bxor, a[1], a[2])
            } else {
                a[2]
            };
            b.jump(join, &[y]);
            b.switch_to_block(join);
            b.ret(&[val]);
        });
        for level in LEVELS {
            let out = optimized(
                &f,
                level,
                &[
                    vec![0, 12, 4],
                    vec![2, 20, 6],
                    vec![u32::MAX as u64, u64::MAX, 1],
                ],
            );
            let convert = level == OptLevel::Speed || (!work && level != OptLevel::Fast);
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Select { .. })),
                usize::from(convert),
                "{level:?}\n{out}"
            );
            if convert {
                assert_eq!(out.layout.len(), 1, "{level:?}\n{out}");
            }
        }
    }
}

#[test]
fn control_flow_cleanup_never_speculates_a_division_or_a_cold_arm() {
    for cold in [false, true] {
        let f = build(&[I32, I64, I64], &[I64], |b, a| {
            let arm = b.create_block();
            let join = b.create_block();
            let val = b.append_block_param(join, I64);
            b.brif(a[0], arm, &[], join, &[a[1]]);
            b.switch_to_block(arm);
            if cold {
                b.mark_cold();
            }
            let x = b.binary(if cold { Isub } else { Udiv }, a[1], a[2]);
            b.jump(join, &[x]);
            b.switch_to_block(join);
            b.ret(&[val]);
        });
        for level in LEVELS {
            let out = optimized(&f, level, &[vec![0, 12, 0], vec![1, 15, 3], vec![3, 4, 2]]);
            assert_eq!(
                count(&out, |d| matches!(d, InstData::Brif { .. })),
                1,
                "{level:?}\n{out}"
            );
        }
    }
}

#[test]
fn branch_tables_keep_the_first_occurrence_per_predecessor() {
    let f = build(&[I32, I32], &[I32], |b, a| {
        let left = b.create_block();
        let right = b.create_block();
        b.brif(a[0], left, &[], right, &[]);
        let arms: Vec<_> = (0..256).map(|_| b.create_block()).collect();
        for src in [left, right] {
            b.switch_to_block(src);
            let targets: Vec<_> = arms
                .iter()
                .cycle()
                .take(1024)
                .map(|&arm| (arm, vec![]))
                .collect();
            b.br_table(a[1], &targets, (arms[15], &[]));
        }
        for (i, &arm) in arms.iter().enumerate() {
            b.switch_to_block(arm);
            let v = b.iconst(I32, i as i64);
            b.ret(&[v]);
        }
    });
    let cfg = Cfg::new(&f);
    let sources = &cfg.succs[f.entry().index()];
    assert_eq!(sources.len(), 2);
    let arms = &cfg.succs[sources[0].index()];
    assert_eq!(arms.len(), 256);
    assert_eq!(arms, &cfg.succs[sources[1].index()]);
    for arm in arms {
        assert_eq!(cfg.preds[arm.index()].len(), 2);
    }
    all(
        &f,
        &[vec![0, 0], vec![1, 257], vec![0, 1023], vec![1, 1024]],
    );
}

#[test]
fn parameter_groups_preserve_distinct_edges_and_follow_chains() {
    // The branch has two argument lists but only one predecessor.
    let mut f = build(&[I32; 3], &[I32; 2], |b, a| {
        let join = b.create_block();
        let x = b.append_block_param(join, I32);
        let y = b.append_block_param(join, I32);
        b.brif_kept(a[0], join, &[a[1], a[2]], join, &[a[2], a[1]]);
        b.switch_to_block(join);
        b.ret(&[x, y]);
    });
    let old = f.clone();
    assert!(!simplify_params(&mut f));
    assert_eq!(f, old);
    let mut f = build(&[I32; 3], &[I32; 2], |b, a| {
        let (left, right, join) = (b.create_block(), b.create_block(), b.create_block());
        let y = b.append_block_param(join, I32);
        let x = b.append_block_param(join, I32);
        let next = b.append_block_param(left, I32);
        let other = b.append_block_param(right, I32);
        b.brif(a[0], left, &[a[2]], right, &[a[2]]);
        b.switch_to_block(left);
        b.jump(join, &[a[1], next]);
        b.switch_to_block(right);
        b.jump(join, &[a[2], other]);
        b.switch_to_block(join);
        b.ret(&[y, x]);
    });
    let before = f.clone();
    assert!(simplify_params(&mut f));
    verify::verify(&f).unwrap();
    assert_eq!(f.blocks[f.layout[3].index()].params.len(), 1);
    assert!(!simplify_params(&mut f));
    for args in [[0, 3, 5], [1, 13, 17]] { assert_eq!(run(&before, &args), run(&f, &args)); }
}

#[test]
fn forwarding_retains_table_arguments_and_empty_cycles() {
    let f = build(&[I32, I32, I32], &[I32], |b, a| {
        let x = b.create_block();
        let y = b.create_block();
        let z = b.create_block();
        let join = b.create_block();
        let val = b.append_block_param(join, I32);
        b.br_table(a[0], &[(x, vec![]), (y, vec![]), (x, vec![])], (z, &[]));
        b.switch_to_block(x);
        b.jump(join, &[a[1]]);
        b.switch_to_block(y);
        b.jump(join, &[a[2]]);
        b.switch_to_block(z);
        b.jump(x, &[]);
        b.switch_to_block(join);
        b.ret(&[val]);
    });
    all(
        &f,
        &[
            vec![0, 12, 4],
            vec![1, 20, 6],
            vec![2, 9, 7],
            vec![10, 5, 8],
        ],
    );
    let f = build(&[], &[], |b, _| {
        let a = b.create_block();
        let c = b.create_block();
        b.jump(a, &[]);
        b.switch_to_block(a);
        b.jump(c, &[]);
        b.switch_to_block(c);
        b.jump(a, &[]);
    });
    for level in LEVELS {
        let out = optimized(&f, level, &[]);
        assert!(!Cfg::new(&out).natural_loops().is_empty());
    }
}

#[test]
fn numbering_passes_opposite_facts_along_long_edges_and_jumps() {
    let mut f = build(&[I32, I32], &[I32; 4], |b, a| {
        let (yes, no, join) = (b.create_block(), b.create_block(), b.create_block());
        for block in [yes, no, join] {
            for _ in 0..4 { b.append_block_param(block, I32); }
        }
        let zero = b.iconst(I32, 0);
        let one = b.iconst(I32, 1);
        let cmp = b.icmp(IntCC::Slt, a[0], a[1]);
        let same = b.icmp(IntCC::Eq, cmp, one);
        let inverse = b.icmp(IntCC::Eq, zero, cmp);
        let args = [same, a[0], inverse, same];
        b.brif(same, yes, &args, no, &args);
        for block in [yes, no] {
            b.switch_to_block(block);
            let mut args = b.block_params(block).to_vec();
            args[3] = same;
            b.jump(join, &args);
        }
        b.switch_to_block(join);
        let args = b.block_params(join).to_vec();
        b.ret(&args);
    });
    let before = f.clone();
    gvn(&mut f);
    verify::verify(&f).unwrap();
    let entry = f.inst(f.terminator(f.entry()).unwrap()).successors();
    for (i, dst) in entry.iter().enumerate() {
        let bit = Some(u64::from(i == 0));
        assert_eq!(const_of(&f, dst.args[0]), bit);
        assert_eq!(const_of(&f, dst.args[3]), bit);
        let next = f.inst(f.terminator(dst.block).unwrap()).successors();
        assert_eq!(const_of(&f, next[0].args[3]), bit);
    }
    for args in [[0, 1], [1, 0], [1, 1], [u32::MAX as u64, 0]] {
        assert_eq!(run(&f, &args), run(&before, &args));
    }
}

#[test]
fn numbering_swaps_comparisons_and_resolves_aliases_on_exit() {
    let mut f = build(&[I32, I32], &[I32; 7], |b, a| {
        let k = b.iconst(I32, -4);
        let sum = b.binary(Iadd, a[0], a[1]);
        let again = b.binary(Iadd, a[1], a[0]);
        let lt = b.icmp(IntCC::Slt, k, sum);
        let same = b.icmp(IntCC::Sgt, again, k);
        let opposite = b.icmp(IntCC::Slt, sum, k);
        let other = b.icmp(IntCC::Ult, k, again);
        let sub = b.binary(Isub, sum, k);
        let rev = b.binary(Isub, k, again);
        b.ret(&[again, lt, same, opposite, other, sub, rev]);
    });
    let before = f.clone();
    gvn(&mut f);
    verify::verify(&f).unwrap();
    assert!(!f.has_pending_aliases());
    assert_eq!(count(&f, |i| matches!(i, InstData::Binary { op: Iadd, .. })), 1);
    assert_eq!(count(&f, |i| matches!(i, InstData::IntCmp { .. })), 3);
    assert_eq!(count(&f, |i| matches!(i, InstData::Binary { op: Isub, .. })), 2);
    for pair in [[0, 3], [u32::MAX as u64, 1], [1 << 31, 0], [u32::MAX as u64 - 3, 0]] {
        assert_eq!(run(&f, &pair), run(&before, &pair));
    }
}

#[test]
fn incoming_keeps_successor_slots_and_duplicate_edges_in_order() {
    let mut f = build(&[I32, I32, I32], &[I32, I32], |b, a| {
        let (other, join) = (b.create_block(), b.create_block());
        let x = b.append_block_param(join, I32);
        let y = b.append_block_param(join, I32);
        b.br_table(a[0], &[(join, vec![a[1], a[2]]), (other, vec![]), (join, vec![a[1], a[0]])], (join, &[a[1], a[1]]));
        b.switch_to_block(other);
        b.jump(join, &[a[1], a[0]]);
        b.switch_to_block(join);
        b.ret(&[x, y]);
    });
    let [entry, other, join] = f.layout[..] else { unreachable!() };
    let table = f.terminator(entry).unwrap();
    let edges = incoming_all(&f);
    assert!(edges.of(entry).is_empty() && edges.of(other).is_empty());
    assert_eq!(edges.of(join), &[(table, 0), (table, 2), (table, 3), (f.terminator(other).unwrap(), 0)]);
    let before = f.clone();
    assert!(simplify_params(&mut f));
    verify::verify(&f).unwrap();
    assert_eq!(f.blocks[join.index()].params.len(), 1);
    for index in 0..4 {
        assert_eq!(run(&f, &[index, 42, 13]), run(&before, &[index, 42, 13]));
    }
}

#[test]
fn parameter_chains_in_reverse_layout_are_compressed() {
    let mut params = Vec::new();
    let mut f = build(&[I32], &[I32], |b, a| {
        let mut v = a[0];
        for _ in 0..2048 {
            let block = b.create_block();
            let p = b.append_block_param(block, I32);
            b.jump(block, &[v]);
            b.switch_to_block(block);
            b.icmp(IntCC::Ult, p, a[0]);
            params.push(p);
            v = p;
        }
        b.ret(&[v]);
    });
    let x = f.blocks[f.entry().index()].params[0];
    f.layout[1..].reverse();
    verify::verify(&f).unwrap();
    assert!(simplify_params(&mut f));
    verify::verify(&f).unwrap();
    assert!(!f.has_pending_aliases());
    for p in params {
        assert_eq!(f.values[p.index()].def, ValueDef::Alias(x));
    }
    assert_eq!(run(&f, &[19]).0, Ok(vec![19]));
}

/// A loop of `n` iterations in which `turn` gets the count from 0 and gives what the next one starts with
/// besides it; the last of that is the result.
fn counted(b: &mut FunctionBuilder, n: Value, first: Value, turn: impl FnOnce(&mut FunctionBuilder, Value, Value) -> Value) {
    let (head, body, end) = (b.create_block(), b.create_block(), b.create_block());
    let i = b.append_block_param(head, I64);
    let ty = b.func.value_type(first);
    let sum = b.append_block_param(head, ty);
    let zero = b.iconst(I64, 0);
    b.jump(head, &[zero, first]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Slt, i, n);
    b.brif(more, body, &[], end, &[]);
    b.switch_to_block(body);
    let next = turn(b, i, sum);
    let one = b.iconst(I64, 1);
    let i = b.binary(Iadd, i, one);
    b.jump(head, &[i, next]);
    b.switch_to_block(end);
    b.ret(&[sum]);
}

fn same_after(f: &Function, inputs: &[Vec<u64>], pass: impl FnOnce(&mut Function) -> bool) -> (Function, bool) {
    let mut out = f.clone();
    let changed = pass(&mut out);
    verify::verify(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
    for args in inputs {
        assert_eq!(run(&out, args), run(f, args), "{args:?}\n{f}\n{out}");
    }
    (out, changed)
}

#[test]
fn what_an_iteration_stores_is_what_the_next_one_starts_with() {
    let flags = MemFlags::new(AliasClass(16)).stable();
    // Two ways that store different values meet before the loop starts again.
    let f = build(&[I64, I64], &[I64], |b, a| {
        let first = b.iconst(I64, 0);
        counted(b, a[1], first, |b, i, sum| {
            let (odd, even, join) = (b.create_block(), b.create_block(), b.create_block());
            let v = b.load_with(MemKind::I64, a[0], 8, flags);
            let sum = b.binary(Iadd, sum, v);
            let one = b.iconst(I64, 1);
            let low = b.binary(Band, i, one);
            let zero = b.iconst(I64, 0);
            let c = b.icmp(IntCC::Ne, low, zero);
            b.brif(c, odd, &[], even, &[]);
            b.switch_to_block(odd);
            let x = b.binary(Bxor, v, i);
            b.store_with(MemKind::I64, a[0], x, 8, flags);
            b.jump(join, &[]);
            b.switch_to_block(even);
            let x = b.binary(Iadd, v, one);
            b.store_with(MemKind::I64, a[0], x, 8, flags);
            b.jump(join, &[]);
            b.switch_to_block(join);
            sum
        });
    });
    let (out, changed) = same_after(&f, &[vec![16, 0], vec![16, 1], vec![16, 9]], |f| carry::carry(f, &mut None));
    assert!(changed);
    let load = |i: &Inst| matches!(out.inst(*i), InstData::Load { .. });
    assert_eq!(count(&out, |d| matches!(d, InstData::Load { .. })), 1, "{out}");
    assert!(out.blocks[out.entry().index()].insts.iter().any(load), "{out}");
}

#[test]
fn a_load_does_not_run_ahead_of_what_checks_its_object() {
    let flags = MemFlags::new(AliasClass(16)).stable();
    // The kind of the object is read again in each iteration, as the loop writes such memory. What is not of
    // that kind ends before the field.
    let f = build(&[I64, I64], &[I64], |b, a| {
        let first = b.iconst(I64, 0);
        let (yes, no) = (b.create_block(), b.create_block());
        counted(b, a[1], first, |b, i, sum| {
            let kind = b.load_with(MemKind::I32, a[0], 0, flags);
            let known = b.iconst(I32, (43i64 * 16) & 0xff | ((43 * 17) & 0xff) << 8 | ((43 * 18) & 0xff) << 16 | ((43 * 19) & 0xff) << 24);
            let c = b.icmp(IntCC::Eq, kind, known);
            b.brif(c, yes, &[], no, &[]);
            b.switch_to_block(no);
            b.mark_cold();
            b.ret(&[sum]);
            b.switch_to_block(yes);
            let v = b.load_with(MemKind::I64, a[0], 200, flags);
            let v = b.binary(Iadd, v, i);
            b.store_with(MemKind::I64, a[0], v, 200, flags);
            b.binary(Iadd, sum, v)
        });
    });
    let inputs = [vec![16, 0], vec![16, 5], vec![248, 3], vec![100, 3]];
    same_after(&f, &inputs, |f| carry::carry(f, &mut None));
    all(&f, &inputs);
}

#[test]
fn what_is_read_of_a_wider_value_is_carried() {
    // A count of 32 bits, stored from 64, and a number stored as its bits.
    let flags = |class| MemFlags::new(AliasClass(class)).stable();
    let f = build(&[I64, I64], &[I64], |b, a| {
        let first = b.iconst(I64, 0);
        counted(b, a[1], first, |b, i, sum| {
            let n = b.load_with(MemKind::I64U32, a[0], 8, flags(16));
            let x = b.load_with(MemKind::F64, a[0], 16, flags(18));
            let step = b.iconst(I64, 0x9000_0000);
            let less = b.binary(Isub, n, step);
            b.store_with(MemKind::I64U32, a[0], less, 8, flags(16));
            let one = b.f64const(1.0);
            let more = b.binary(BinaryOp::Fadd, x, one);
            let bits = b.convert(ConvOp::Bitcast, I64, more);
            b.store_with(MemKind::I64, a[0], bits, 16, flags(18));
            let x = b.convert(ConvOp::Bitcast, I64, x);
            let sum = b.binary(Iadd, sum, n);
            let sum = b.binary(Bxor, sum, x);
            b.binary(Iadd, sum, i)
        });
    });
    let (out, _) = same_after(&f, &[vec![16, 0], vec![16, 1], vec![16, 9]], |f| carry::carry(f, &mut None));
    assert_eq!(count(&out, |d| matches!(d, InstData::Load { .. })), 2, "{out}");
    let load = |i: &&Inst| matches!(out.inst(**i), InstData::Load { .. });
    assert_eq!(out.blocks[out.entry().index()].insts.iter().filter(load).count(), 2, "{out}");
}

#[test]
fn a_header_is_read_ahead_of_what_is_asked_next_to_it() {
    let loads_ahead = |flags: MemFlags| {
        let f = build(&[I64, I64], &[I64], |b, a| {
            let first = b.iconst(I64, 0);
            let (yes, no) = (b.create_block(), b.create_block());
            counted(b, a[1], first, |b, i, sum| {
                let n = b.load_with(MemKind::I64, a[0], 8, MemFlags::new(AliasClass(16)).stable());
                let last = b.iconst(I64, 77);
                let c = b.icmp(IntCC::Ne, n, last);
                b.brif(c, yes, &[], no, &[]);
                b.switch_to_block(no);
                b.mark_cold();
                b.ret(&[sum]);
                b.switch_to_block(yes);
                let v = b.load_with(MemKind::I64, a[0], 24, flags);
                let v = b.binary(Iadd, v, i);
                b.store_with(MemKind::I64, a[0], v, 24, flags);
                b.binary(Iadd, sum, v)
            });
        });
        let (out, _) = same_after(&f, &[vec![16, 0], vec![16, 1], vec![16, 9]], |f| carry::carry(f, &mut None));
        let entry = &out.blocks[out.entry().index()].insts;
        entry.iter().filter(|&&i| matches!(out.inst(i), InstData::Load { .. }) && out.mem_flags(i).class == flags.class).count()
    };
    let flags = MemFlags::new(AliasClass(18));
    assert_eq!(loads_ahead(flags.stable()), 0);
    assert_eq!(loads_ahead(flags.header()), 1);
}

#[test]
fn nothing_is_read_ahead_on_a_way_without_an_address() {
    // One way to the loop has no address. What tells asks the number that chose it, not the address.
    // With `twice` that way is there two times. With `word` what comes to the loop has bits above the address.
    let top = 0xfffcu64;
    let loads_ahead = |none: bool, twice: bool, word: bool| {
        let mut f = build(&[I64, I64, I64], &[I64], |b, a| {
            let (with, front) = (b.create_block(), b.create_block());
            let mut place = b.append_block_param(front, I64);
            let zero = b.iconst(I64, 0);
            let on = b.icmp(IntCC::Ne, a[2], zero);
            let other = if none { zero } else { a[1] };
            b.brif(on, with, &[], front, &[other]);
            b.switch_to_block(with);
            if twice {
                b.brif(on, front, &[a[0]], front, &[zero]);
            } else {
                b.jump(front, &[a[0]]);
            }
            b.switch_to_block(front);
            if word {
                let mask = b.iconst(I64, (1 << 48) - 1);
                place = b.binary(Band, place, mask);
            }
            let (yes, no) = (b.create_block(), b.create_block());
            counted(b, a[2], zero, |b, i, sum| {
                b.brif(on, yes, &[], no, &[]);
                b.switch_to_block(no);
                b.mark_cold();
                b.ret(&[sum]);
                b.switch_to_block(yes);
                let v = b.load_with(MemKind::I64, place, 8, MemFlags::new(AliasClass(18)).header());
                let v = b.binary(Iadd, v, i);
                b.store_with(MemKind::I64, place, v, 8, MemFlags::new(AliasClass(18)).header());
                b.binary(Iadd, sum, v)
            });
        });
        f.top = word.then_some((48, top));
        let above = if word { top << 48 } else { 0 };
        let (at, other) = (above | 16, above | 8);
        let (out, _) = same_after(&f, &[vec![at, other, 0], vec![at, other, 1], vec![at, other, 9]], |f| carry::carry(f, &mut None));
        let cfg = Cfg::new(&out);
        let ahead = |b: &&Block| !cfg.natural_loops().iter().any(|l| l.blocks.contains(b));
        let insts = out.layout.iter().filter(ahead).flat_map(|b| &out.blocks[b.index()].insts);
        let from: Vec<Value> = insts.filter_map(|&i| match *out.inst(i) {
            InstData::Load { addr, .. } => Some(out.resolve(addr)),
            _ => None,
        }).collect();
        (from.len(), from.iter().all(|a| out.blocks[0].params.contains(a)))
    };
    // Read from the address itself, on the way that has it.
    assert_eq!(loads_ahead(true, false, false), (1, true));
    assert_eq!(loads_ahead(true, true, false), (0, true));
    assert_eq!(loads_ahead(false, false, false), (1, false));
    assert_eq!(loads_ahead(true, false, true), (0, true));
    assert_eq!(loads_ahead(false, false, true), (1, false));
}

#[test]
fn the_low_half_of_a_sum_takes_no_wide_values() {
    let sum = |op: BinaryOp, twice: bool| {
        build(&[I32, I32, I64], &[I64], |b, a| {
            let x = b.convert(ConvOp::Sext, I64, a[0]);
            let y = b.convert(ConvOp::Uext, I64, a[1]);
            let s = b.binary(op, x, y);
            let s = b.binary(Isub, s, a[2]);
            let low = b.convert(ConvOp::Wrap, I32, s);
            let low = b.convert(ConvOp::Uext, I64, low);
            let out = if twice { b.binary(Bxor, low, s) } else { low };
            b.ret(&[out]);
        })
    };
    let big = u32::MAX as u64;
    let inputs = [vec![big, big, 1], vec![1 << 31, 1 << 31, 0], vec![7, 9, u64::MAX], vec![big, 1, 1 << 40]];
    for op in [Iadd, Isub, Band, Bor, Bxor] {
        let (out, changed) = same_after(&sum(op, false), &inputs, halves::low_sums);
        assert!(changed && count(&out, |d| matches!(d, InstData::Binary { args, .. } if out.value_type(args[0]) == I32)) == 2, "{out}");
        // The sum is needed as a whole all the same.
        assert!(!same_after(&sum(op, true), &inputs, halves::low_sums).1);
    }
}

#[test]
fn a_test_that_a_loop_ends_by_and_one_that_never_changes_are_made_ahead() {
    // What asks whether to stop is one branch: on a flag that stays as it is, and on a count of its own.
    let f = build(&[I64, I64, I32], &[I64], |b, a| {
        let (head, go, body, stop, end) = (b.create_block(), b.create_block(), b.create_block(), b.create_block(), b.create_block());
        let [i, left, sum] = [(); 3].map(|_| b.append_block_param(head, I64));
        let zero = b.iconst(I64, 0);
        b.jump(head, &[zero, a[1], zero]);
        b.switch_to_block(head);
        b.mark_many_trips();
        let one = b.iconst(I64, 1);
        let less = b.binary(Isub, left, one);
        let out = b.icmp(IntCC::Slt, less, zero);
        let any = b.binary(Bor, a[2], out);
        b.brif(any, stop, &[], go, &[]);
        b.switch_to_block(stop);
        b.mark_cold();
        let minus = b.binary(Isub, zero, sum);
        b.ret(&[minus]);
        b.switch_to_block(go);
        let more = b.icmp(IntCC::Slt, i, a[0]);
        b.brif(more, body, &[], end, &[]);
        b.switch_to_block(body);
        let sq = b.binary(Imul, i, i);
        let sum2 = b.binary(Iadd, sum, sq);
        let next = b.binary(Iadd, i, one);
        b.jump(head, &[next, less, sum2]);
        b.switch_to_block(end);
        b.ret(&[sum]);
    });
    let minus = -3i64 as u64;
    let inputs = [
        vec![0, 0, 0], vec![0, 1, 0], vec![5, 100, 0], vec![5, 6, 0], vec![5, 5, 0], vec![5, 4, 0], vec![5, 100, 1], vec![minus, 9, 0], vec![9, minus, 0],
    ];
    all(&f, &inputs);
}

#[test]
fn an_address_of_two_values_from_outside_a_loop_reads_the_same() {
    let f = build(&[I64, I64, I64], &[I64], |b, a| {
        let first = b.iconst(I64, 0);
        counted(b, a[2], first, |b, i, sum| {
            let three = b.iconst(I64, 3);
            let by = b.binary(Ishl, i, three);
            let x = b.binary(Iadd, a[0], by);
            let y = b.binary(Iadd, a[1], by);
            let v = b.load(MemKind::I64, x, 0);
            let w = b.load(MemKind::I64, y, 0);
            let v = b.binary(Iadd, v, w);
            b.store(MemKind::I64, y, v, 0);
            b.binary(Bxor, sum, v)
        });
    });
    for level in LEVELS {
        let out = optimized(&f, level, &[vec![0, 64, 4]]);
        #[cfg(target_arch = "x86_64")]
        {
            let code = crate::x64::compile(&out, &crate::x64::Config::host(None)).unwrap();
            let (_keep, addrs) = crate::x64::load(&[code], |_, _| None).unwrap();
            // SAFETY: a host-ABI function of three integers, the first two of them addresses of memory that is
            // valid for what it reads and writes; `_keep` keeps the code.
            let run: extern "C" fn(*mut u64, *mut u64, u64) -> u64 = unsafe { std::mem::transmute(addrs[0] as usize) };
            let mut mem: Vec<u64> = (0..32).map(|i| i * 0x0101_0101_0305).collect();
            let mut want = mem.clone();
            let mut sum = 0;
            for i in 0..4 {
                want[8 + i] = want[8 + i].wrapping_add(want[i]);
                sum ^= want[8 + i];
            }
            let at = mem.as_mut_ptr();
            assert_eq!((run(at, at.wrapping_add(8), 4), &mem), (sum, &want), "{level:?}");
        }
    }
}

/// Counts from `first` in steps of one up to the first F64 parameter, with the bits of the remainders by `k`, or by the
/// second one, in a sum.
fn remainders(first: f64, k: Option<f64>) -> Function {
    build(&[F64, F64], &[I64], |b, a| {
        let [head, body, rest, end, far] = std::array::from_fn(|_| b.create_block());
        let i = b.append_block_param(head, F64);
        let sum = b.append_block_param(head, I64);
        let (start, one, most) = (b.f64const(first), b.f64const(1.0), b.f64const(BinaryOp::MOST_DIVIDEND));
        let size = k.map_or(a[1], |k| b.f64const(k));
        let none = b.iconst(I64, 0);
        b.jump(head, &[start, none]);
        b.switch_to_block(head);
        let more = b.fcmp(FloatCC::Lt, i, a[0]);
        b.brif(more, body, &[], end, &[]);
        b.switch_to_block(body);
        let above = b.unary(UnaryOp::Fabs, i);
        let near = b.fcmp(FloatCC::Le, above, most);
        b.brif(near, rest, &[], far, &[]);
        b.switch_to_block(far);
        b.mark_cold();
        let minus = b.iconst(I64, -1);
        b.ret(&[minus]);
        b.switch_to_block(rest);
        let r = b.binary(Frem, i, size);
        let bits = b.convert(ConvOp::Bitcast, I64, r);
        let turned = b.iconst(I64, 5);
        let turned = b.binary(Rotl, sum, turned);
        let more = b.binary(Bxor, turned, bits);
        let next = b.binary(Fadd, i, one);
        b.jump(head, &[next, more]);
        b.switch_to_block(end);
        b.ret(&[sum]);
    })
}

#[test]
fn the_remainder_of_a_counter_is_one_of_integers() {
    for k in [1.0f64, 7.0, 8.0, 200.0, 4294967296.0] {
        let inputs: Vec<_> = [0.0, 1.0, 9.0, 21.5, -4.0, f64::NAN].iter().map(|n: &f64| vec![n.to_bits(), k.to_bits()]).collect();
        for f in [remainders(0.0, Some(k)), remainders(0.0, None)] {
            let out = optimized(&f, OptLevel::Speed, &inputs);
            assert_eq!(count(&out, |d| matches!(d, InstData::Binary { op: Frem, .. } | InstData::Unary { op: UnaryOp::Fabs, .. })), 0, "{out}");
            all(&f, &inputs);
        }
    }
}

#[test]
fn the_remainder_of_a_negative_counter_keeps_the_sign_of_zero() {
    for k in [1.0f64, 3.0, 8.0] {
        let inputs: Vec<_> = [0.0, 9.0, -4.0, -6.0].iter().map(|n: &f64| vec![n.to_bits(), k.to_bits()]).collect();
        for k in [Some(k), None] {
            all(&remainders(-9.0, k), &inputs);
            all(&remainders(-0.0, k), &inputs);
        }
    }
}

/// A loop that goes on while `cc` holds between a number that grows by `step` and the second parameter, with
/// a budget (the third) that a rare way fills again, at once (`refills`) or by leaving, and an index below the
/// fourth. It gives the bits of all that it saw.
fn budgeted(cc: IntCC, step: i64, refills: bool) -> Function {
    build(&[I64, I64, I64, I64], &[I64], |b, a| {
        let [head, go, body, spent, read, miss, latch, end] = std::array::from_fn(|_| b.create_block());
        let [x, left, sum, at] = [(); 4].map(|_| b.append_block_param(head, I64));
        let seen = b.append_block_param(latch, I64);
        let (zero, one, by) = (b.iconst(I64, 0), b.iconst(I64, 1), b.iconst(I64, step));
        b.jump(head, &[a[0], a[2], zero, zero]);
        b.switch_to_block(head);
        b.mark_many_trips();
        let less = b.binary(Isub, left, one);
        let out = b.icmp(IntCC::Slt, less, zero);
        b.brif(out, spent, &[], go, &[]);
        b.switch_to_block(spent);
        b.mark_cold();
        let turned = b.binary(Bxor, sum, x);
        if refills {
            let full = b.iconst(I64, 40);
            let turned = b.binary(Iadd, turned, full);
            b.jump(head, &[x, full, turned, at]);
        } else {
            let turned = b.binary(Isub, zero, turned);
            b.ret(&[turned]);
        }
        b.switch_to_block(go);
        let more = b.icmp(cc, x, a[1]);
        b.brif(more, body, &[], end, &[]);
        b.switch_to_block(body);
        let inside = b.icmp(IntCC::Ult, at, a[3]);
        b.brif(inside, read, &[], miss, &[]);
        b.switch_to_block(miss);
        b.mark_cold();
        let odd = b.binary(Iadd, sum, left);
        b.jump(latch, &[odd]);
        b.switch_to_block(read);
        let turned = b.binary(Rotl, sum, one);
        let turned = b.binary(Iadd, turned, x);
        b.jump(latch, &[turned]);
        b.switch_to_block(latch);
        let x = b.binary(Iadd, x, by);
        let at = b.binary(Iadd, at, one);
        b.jump(head, &[x, less, seen, at]);
        b.switch_to_block(end);
        let turned = b.binary(Iadd, sum, left);
        b.ret(&[turned]);
    })
}

#[test]
fn a_loop_runs_up_to_the_iteration_that_a_test_fails_in() {
    use IntCC::*;
    for (cc, step) in [(Slt, 1), (Slt, 4), (Sle, 1), (Sle, 2), (Sgt, -1), (Sge, -8), (Ult, 1), (Ule, 2), (Ugt, -1), (Uge, -2)] {
        let ends = |turns: i64| {
            let first = if step > 0 { 3 } else { 5000 };
            (first, first + turns * step)
        };
        let mut inputs = Vec::new();
        for turns in [-1, 0, 1, 16, 17, 40, 95] {
            let (first, last) = ends(turns);
            for budget in [-2, 0, 1, 17, 18, turns, turns + 1, turns + 2, 1000] {
                for length in [0, 1, 17, 18, turns, turns + 1, 1000, -1] {
                    inputs.push([first, last, budget, length].map(|n| n as u64).to_vec());
                }
            }
        }
        let f = budgeted(cc, step, true);
        all(&f, &inputs);
        let mut out = f.clone();
        optimize_for_target(&mut out, OptLevel::Balanced, true);
        assert!(Cfg::new(&out).natural_loops().len() > 1, "{cc:?} {step}\n{out}");
        // Where the number wraps around, or nearly: only the budget ends some of these.
        let (least, most) = if matches!(cc, Slt | Sle | Sgt | Sge) { (i64::MIN, i64::MAX) } else { (0, -1) };
        for (first, last) in [(least, most), (most, least), (most.wrapping_sub(20), most), (least.wrapping_add(20), least)] {
            inputs.push([first, last, 30, 25].map(|n: i64| n as u64).to_vec());
        }
        all(&budgeted(cc, step, false), &inputs);
    }
}

/// A sum that starts with the F64 parameter and has 32 bits from the first iteration on.
fn hashes() -> Function {
    build(&[I64, F64], &[F64], |b, a| {
        counted(b, a[0], a[1], |b, i, sum| {
            let (low, turn) = (b.convert(ConvOp::ToInt32Modulo, I32, sum), b.convert(ConvOp::Wrap, I32, i));
            let mixed = b.binary(Bxor, low, turn);
            let by = b.iconst(I32, 16_777_619);
            let mixed = b.binary(Imul, mixed, by);
            b.convert(ConvOp::FromUint, F64, mixed)
        });
    })
}

/// A loop inside of another. Both step a clock down that starts at the argument, or at `full` if there is one,
/// and end with it. `on` tells what the outer one goes on with of its own clock, that of the inner one behind
/// it and a full one. Gives how often the inner one turned, and the block that counts it.
fn clocks(full: Option<i64>, on: impl FnOnce(&mut FunctionBuilder, [Value; 3]) -> Value) -> (Function, Block) {
    let mut inner = Block(0);
    let f = build(&[I64], &[I64], |b, a| {
        let [outer, start, head, body, behind, latch, end] = std::array::from_fn(|_| b.create_block());
        let [left, turns] = [(); 2].map(|_| b.append_block_param(outer, I64));
        let [own, some, k] = [(); 3].map(|_| b.append_block_param(head, I64));
        let sum = b.append_block_param(end, I64);
        let (zero, one, seven) = (b.iconst(I64, 0), b.iconst(I64, 1), b.iconst(I64, 7));
        let full = full.map_or(a[0], |n| b.iconst(I64, n));
        b.jump(outer, &[full, zero]);
        b.switch_to_block(outer);
        let more = b.icmp(IntCC::Sgt, left, zero);
        b.brif(more, start, &[], end, &[turns]);
        b.switch_to_block(start);
        b.jump(head, &[left, turns, zero]);
        b.switch_to_block(head);
        let less = b.binary(Isub, own, one);
        let out = b.icmp(IntCC::Slt, less, zero);
        b.brif(out, behind, &[], body, &[]);
        b.switch_to_block(body);
        inner = body;
        let some_more = b.binary(Iadd, some, one);
        let k_more = b.binary(Iadd, k, one);
        let again = b.icmp(IntCC::Slt, k_more, seven);
        b.brif(again, head, &[less, some_more, k_more], behind, &[]);
        b.switch_to_block(behind);
        b.jump(latch, &[]);
        b.switch_to_block(latch);
        let next = on(b, [left, own, full]);
        let next = b.binary(Isub, next, one);
        let above = b.icmp(IntCC::Sge, next, zero);
        b.brif(above, outer, &[next, some], end, &[some]);
        b.switch_to_block(end);
        b.ret(&[sum]);
    });
    (f, inner)
}

#[test]
fn blocks_run_as_often_as_a_clock_allows() {
    let times = |f: &Function, b: Block| super::turns::times(f, &Cfg::new(f), None)[b.index()];
    // The outer loop goes on where the inner one left off.
    let (f, inner) = clocks(Some(100), |_, [_, own, _]| own);
    let ran = run(&f, &[0]).0.unwrap()[0];
    assert!((ran..=103).contains(&times(&f, inner)), "{ran} {}\n{f}", times(&f, inner));
    // It forgets what the inner one did.
    let (f, inner) = clocks(Some(100), |_, [left, ..]| left);
    let ran = run(&f, &[0]).0.unwrap()[0];
    assert!(ran > 103 && (ran..=100 * 100 * 2).contains(&times(&f, inner)), "{ran} {}\n{f}", times(&f, inner));
    // So it does on one of two ways.
    let (f, inner) = clocks(Some(100), |b, [left, own, _]| {
        let bits = b.iconst(I64, 1);
        let low = b.binary(Band, left, bits);
        let low = b.icmp(IntCC::Uge, low, bits);
        b.select(low, left, own)
    });
    let ran = run(&f, &[0]).0.unwrap()[0];
    assert!(ran > 103 && ran <= times(&f, inner), "{ran} {}\n{f}", times(&f, inner));
    // The clock may start again, or anywhere.
    let (f, inner) = clocks(Some(100), |b, [left, own, full]| {
        let bits = b.iconst(I64, 64);
        let low = b.binary(Band, left, bits);
        let low = b.icmp(IntCC::Uge, low, bits);
        b.select(low, own, full)
    });
    assert_eq!(times(&f, inner), u64::MAX, "{f}");
    let (f, inner) = clocks(None, |_, [_, own, _]| own);
    assert_eq!(times(&f, inner), u64::MAX, "{f}");
}

/// Two loops that count the turns of the inner one. A turn of the outer one takes `first` from the clock as it
/// begins, and one of the inner one `each`.
fn early_clock(first: i64, each: i64) -> (Function, Block) {
    let mut inner = Block(0);
    let f = build(&[I64], &[I64], |b, a| {
        let [outer, start, head, body, behind, end] = std::array::from_fn(|_| b.create_block());
        let [left, turns] = [(); 2].map(|_| b.append_block_param(outer, I64));
        let [own, some] = [(); 2].map(|_| b.append_block_param(head, I64));
        let sum = b.append_block_param(end, I64);
        let (zero, one, seven) = (b.iconst(I64, 0), b.iconst(I64, 1), b.iconst(I64, 7));
        let (first, each, full) = (b.iconst(I64, first), b.iconst(I64, each), b.iconst(I64, 100));
        b.jump(outer, &[full, zero]);
        b.switch_to_block(outer);
        let next = b.binary(Isub, left, first);
        let out = b.icmp(IntCC::Slt, next, zero);
        b.brif(out, end, &[turns], start, &[]);
        b.switch_to_block(start);
        b.jump(head, &[next, turns]);
        b.switch_to_block(head);
        let more = b.binary(Iadd, some, one);
        let mixed = b.binary(Iadd, more, a[0]);
        let mixed = b.binary(Band, mixed, seven);
        let stops = b.icmp(IntCC::Eq, mixed, zero);
        b.brif(stops, behind, &[], body, &[]);
        b.switch_to_block(body);
        inner = body;
        let less = b.binary(Isub, own, each);
        let above = b.icmp(IntCC::Sge, less, zero);
        b.brif(above, head, &[less, more], end, &[more]);
        b.switch_to_block(behind);
        b.jump(outer, &[own, more]);
        b.switch_to_block(end);
        b.ret(&[sum]);
    });
    (f, inner)
}

#[test]
fn a_clock_may_step_anywhere_in_a_turn() {
    let times = |f: &Function, b: Block| super::turns::times(f, &Cfg::new(f), None)[b.index()];
    for (first, each) in [(1, 1), (3, 1), (1, 5)] {
        let (f, inner) = early_clock(first, each);
        for from in 0..8 {
            let ran = run(&f, &[from]).0.unwrap()[0];
            assert!((ran..=2 * 103).contains(&times(&f, inner)), "{first} {each} {from}: {ran} {}\n{f}", times(&f, inner));
        }
    }
    // One of the loops goes on with the same number.
    for (first, each) in [(0, 1), (1, 0)] {
        let (f, inner) = early_clock(first, each);
        assert_eq!(times(&f, inner), u64::MAX, "{first} {each}\n{f}");
    }
}

#[test]
fn only_what_an_irregular_cycle_runs_is_unknown() {
    let mut all = [Block(0); 5];
    let f = build(&[I32, I32], &[I32], |b, a| {
        let blocks @ [before, left, right, both, end] = std::array::from_fn(|_| b.create_block());
        all = blocks;
        let one = b.iconst(I32, 1);
        b.jump(before, &[]);
        b.switch_to_block(before);
        b.brif(a[0], left, &[], right, &[]);
        b.switch_to_block(left);
        b.jump(right, &[]);
        b.switch_to_block(right);
        let bit = b.binary(Band, a[1], one);
        b.brif(bit, both, &[], end, &[]);
        b.switch_to_block(both);
        b.brif(a[0], left, &[], end, &[]);
        b.switch_to_block(end);
        b.ret(&[one]);
    });
    let times = super::turns::times(&f, &Cfg::new(&f), None);
    assert_eq!(all.map(|b| times[b.index()]), [1, u64::MAX, u64::MAX, u64::MAX, 1], "{f}");
}

#[test]
fn integer_arguments_keep_each_table_slot_and_the_default_distinct() {
    let mut f = build(&[I32, I32], &[I64, I32], |b, a| {
        let (other, join) = (b.create_block(), b.create_block());
        let x = b.append_block_param(join, F64);
        let y = b.append_block_param(join, I32);
        let signed = b.convert(ConvOp::FromSint, F64, a[1]);
        let (k, fallback) = (b.f64const(-11.0), b.f64const(31.0));
        b.br_table(a[0], &[(join, vec![signed, a[1]]), (other, vec![]), (join, vec![k, a[0]])], (join, &[fallback, a[1]]));
        b.switch_to_block(other);
        let n = b.iconst(I64, 42);
        b.ret(&[n, a[0]]);
        b.switch_to_block(join);
        let n = b.convert(ConvOp::ToSintAny, I64, x);
        b.ret(&[n, y]);
    });
    let before = f.clone();
    assert!(integers::keep_integers(&mut f, &mut None, &[]));
    verify::verify(&f).unwrap();
    let join = f.layout[2];
    let params = &f.blocks[join.index()].params;
    assert_eq!(params.iter().map(|&v| f.value_type(v)).collect::<Vec<_>>(), [I32, I64]);
    for index in 0..4 {
        for x in [9, u32::MAX as u64] {
            assert_eq!(run(&f, &[index, x]), run(&before, &[index, x]));
        }
    }
}

#[test]
fn sums_of_integers_are_integers_while_they_are_exact() {
    let sum = |n: Option<i64>, by: i64| {
        build(&[I64, F64], &[F64], |b, a| {
            let n = n.map_or(a[0], |n| b.iconst(I64, n));
            let zero = b.f64const(0.0);
            counted(b, n, zero, |b, i, sum| {
                let mask = b.iconst(I64, (1 << by) - 1);
                let i = b.binary(Band, i, mask);
                let number = b.convert(ConvOp::FromSint, F64, i);
                b.binary(Fadd, sum, number)
            });
        })
    };
    for (n, by, whole) in [(Some(1000), 20, true), (Some(100_000), 33, true), (Some(100_000), 39, false), (Some(1 << 36), 30, false), (None, 20, false)] {
        let f = sum(n, by);
        let inputs: Vec<_> = if n.is_none_or(|n| n < 10_000) { [0u64, 1, 9].iter().map(|&n| vec![n, 0]).collect() } else { Vec::new() };
        let out = optimized(&f, OptLevel::Balanced, &inputs);
        assert_eq!(count(&out, |d| matches!(d, InstData::Binary { op: Fadd, .. })) == 0, whole, "{n:?} {by}\n{out}");
        all(&f, &inputs);
    }
}

#[test]
fn what_is_computed_with_a_counter_is_exact_when_the_clock_stops_it() {
    // The loop ends by a number that nothing is known of, or by its clock.
    let sum = |clock: Option<i64>, by: f64| {
        build(&[I64, F64], &[F64], |b, a| {
            let [head, body, latch, end] = std::array::from_fn(|_| b.create_block());
            let left = b.append_block_param(head, I64);
            let [i, sum] = [(); 2].map(|_| b.append_block_param(head, F64));
            let out = b.append_block_param(end, F64);
            let (one, zero, whole, by) = (b.iconst(I64, 1), b.f64const(0.0), b.f64const(1.0), b.f64const(by));
            let none = b.iconst(I64, 0);
            let full = clock.map_or(a[0], |n| b.iconst(I64, n));
            b.jump(head, &[full, zero, zero]);
            b.switch_to_block(head);
            let more = b.fcmp(FloatCC::Lt, i, a[1]);
            b.brif(more, body, &[], end, &[sum]);
            b.switch_to_block(body);
            let times = b.binary(Fmul, i, by);
            let sum = b.binary(Fadd, sum, times);
            let i = b.binary(Fadd, i, whole);
            let less = b.binary(Isub, left, one);
            let above = b.icmp(IntCC::Sge, less, none);
            b.brif(above, latch, &[], end, &[sum]);
            b.switch_to_block(latch);
            b.jump(head, &[less, i, sum]);
            b.switch_to_block(end);
            b.ret(&[out]);
        })
    };
    let ends = [0.0, 0.5, 1.0, 7.0, 99.5, 1e300, f64::NAN, f64::INFINITY];
    for (clock, by, whole) in [(Some(100), 3.0, true), (Some(40_000), 1000.0, true), (Some(1 << 30), 1e9, false), (Some(100), 0.5, false), (None, 3.0, false)] {
        let f = sum(clock, by);
        let inputs: Vec<_> = ends.iter().filter(|_| clock.is_none_or(|n| n <= 100)).map(|x| vec![50, x.to_bits()]).collect();
        let out = optimized(&f, OptLevel::Balanced, &inputs);
        let floats = count(&out, |d| matches!(d, InstData::Binary { op: Fadd | Fmul, .. }));
        assert_eq!(floats == 0, whole, "{clock:?} {by}\n{out}");
        all(&f, &inputs);
    }
}

#[test]
fn a_number_that_is_whole_after_one_iteration_starts_as_anything() {
    let firsts = [0.0, -0.0, 1.0, -7.0, 0.5, -1.5, f64::NAN, f64::INFINITY, 1e300, 4294967296.0, -2147483649.0, 9007199254740994.0, 4503599627370497.0];
    let inputs: Vec<_> = firsts.iter().flat_map(|x: &f64| [0u64, 1, 2, 9].map(|n| vec![n, x.to_bits()])).collect();
    all(&hashes(), &inputs);
}

#[test]
fn the_low_half_of_an_integer_that_a_double_rounds_is_not_its_own() {
    // The start is tested to be one that an F64 holds, or not.
    for tested in [false, true] {
        let f = build(&[I64, I64], &[I64], |b, a| {
            let (near, far) = (b.create_block(), b.create_block());
            let half = b.iconst(I64, 1 << 52);
            let above = b.binary(Iadd, a[1], half);
            let span = b.iconst(I64, if tested { 1 << 53 } else { -1 });
            let fits = b.icmp(IntCC::Ule, above, span);
            b.brif(fits, near, &[], far, &[]);
            b.switch_to_block(far);
            b.ret(&[half]);
            b.switch_to_block(near);
            counted(b, a[0], a[1], |b, i, sum| {
                let number = b.convert(ConvOp::FromSint, F64, sum);
                let (low, turn) = (b.convert(ConvOp::ToInt32Modulo, I32, number), b.convert(ConvOp::Wrap, I32, i));
                let mixed = b.binary(Bxor, low, turn);
                let by = b.iconst(I32, 5);
                let mixed = b.binary(Imul, mixed, by);
                b.convert(ConvOp::Uext, I64, mixed)
            });
        });
        let firsts = [0, 1, -1, (1 << 53) + 1, (1 << 60) + 257, -(1 << 53) - 1, i64::MAX, i64::MIN, (1 << 52) - 1, -(1 << 52)];
        let inputs: Vec<_> = firsts.iter().flat_map(|&x| [0u64, 1, 2, 9].map(|n| vec![n, x as u64])).collect();
        let out = optimized(&f, OptLevel::Balanced, &inputs);
        assert_eq!(count(&out, |d| matches!(d, InstData::Convert { op: ConvOp::ToInt32Modulo, .. })) == 0, tested, "{out}");
        all(&f, &inputs);
    }
}

#[test]
fn a_test_that_lets_some_nans_through_does_not_stand_for_one_that_does_not() {
    const FIRST: u64 = (f64::INFINITY.to_bits() << 1) + 1;
    // The NaN of numbers passes this one.
    const TAGS: u64 = 0xfff2 << 48;
    let words = [0, 1.5f64.to_bits(), (-2.5f64).to_bits(), f64::INFINITY.to_bits(), f64::NEG_INFINITY.to_bits(), 0x7ff8 << 48, 0xfff8 << 48, 0x7ff9 << 48, FIRST >> 1, u64::MAX];
    let inputs: Vec<Vec<u64>> = words.iter().map(|&w| vec![w]).collect();
    for (limit, as_words, alone) in [(FIRST, false, true), (TAGS, false, false), (FIRST, true, true), (TAGS, true, false)] {
        let f = build(&[I64], &[I64], |b, a| {
            let [on, usual, first, second] = std::array::from_fn(|_| b.create_block());
            let same = if as_words {
                let nan = b.iconst(I64, 0x7ff8 << 48);
                b.icmp(IntCC::Ne, a[0], nan)
            } else {
                let x = b.convert(ConvOp::Bitcast, F64, a[0]);
                b.fcmp(FloatCC::Eq, x, x)
            };
            b.brif(same, on, &[], first, &[]);
            b.switch_to_block(on);
            let (twice, limit) = (b.binary(Iadd, a[0], a[0]), b.iconst(I64, limit as i64));
            let below = b.icmp(IntCC::Ult, twice, limit);
            b.brif(below, usual, &[], second, &[]);
            b.switch_to_block(usual);
            b.ret(&[a[0]]);
            for (way, k) in [(first, 1), (second, 2)] {
                b.switch_to_block(way);
                b.func.blocks[way.index()].cold = true;
                let k = b.iconst(I64, k);
                b.ret(&[k]);
            }
        });
        let (out, changed) = same_after(&f, &inputs, |f| {
            let cfg = Cfg::new(f);
            super::flow::stronger_first(f, &cfg)
        });
        assert_eq!(changed, alone, "{limit:x} {as_words}\n{out}");
        all(&f, &inputs);
    }
}

#[test]
fn a_test_that_implies_those_before_it_is_made_alone() {
    const TAG: u64 = 0xfffc << 48;
    const HOLE: u64 = 0x7ffa << 48;
    // Which of the tests of a word fails first; else its lower part, and whether it is a number.
    let f = build(&[I64], &[I64], |b, a| {
        let ways: Vec<Block> = (0..5).map(|_| b.create_block()).collect();
        let next = |b: &mut FunctionBuilder, cond: Value, goes: bool, rare: Block| {
            let on = b.create_block();
            if goes { b.brif(cond, on, &[], rare, &[]) } else { b.brif(cond, rare, &[], on, &[]) }
            b.switch_to_block(on);
        };
        let number = b.create_block();
        let (first, tag) = (b.iconst(I64, 1 << 63), b.iconst(I64, TAG as i64));
        let object = b.icmp(IntCC::Uge, a[0], first);
        b.brif(object, ways[0], &[], number, &[]);
        b.switch_to_block(ways[0]);
        let (hole, bit, null) = (b.iconst(I64, HOLE as i64), b.iconst(I64, 1 << 48), b.iconst(I64, 0x7ff9 << 48));
        let whole = b.icmp(IntCC::Ne, a[0], hole);
        next(b, whole, true, ways[1]);
        let either = b.binary(Bor, a[0], bit);
        let nothing = b.icmp(IntCC::Eq, either, null);
        next(b, nothing, false, ways[2]);
        let object = b.icmp(IntCC::Uge, a[0], tag);
        next(b, object, true, ways[3]);
        let low = b.binary(Bxor, a[0], tag);
        b.ret(&[low]);
        b.switch_to_block(number);
        let whole = b.icmp(IntCC::Ne, a[0], hole);
        next(b, whole, true, ways[1]);
        let x = b.convert(ConvOp::Bitcast, F64, a[0]);
        let (one, two) = (b.icmp(IntCC::Eq, a[0], null), b.iconst(I64, (HOLE - 1) as i64));
        let two = b.icmp(IntCC::Eq, a[0], two);
        let either = b.binary(Bor, one, two);
        next(b, either, false, ways[2]);
        let known = b.fcmp(FloatCC::Eq, x, x);
        next(b, known, true, ways[4]);
        let twice = b.binary(Fadd, x, x);
        let twice = b.convert(ConvOp::Bitcast, I64, twice);
        b.ret(&[twice]);
        for (k, &way) in ways.iter().enumerate().skip(1) {
            b.switch_to_block(way);
            b.func.blocks[way.index()].cold = true;
            let k = b.iconst(I64, k as i64);
            b.ret(&[k]);
        }
    });
    let words = [0, 1, HOLE, HOLE + 1, HOLE - 1, 0x7ff9 << 48, 0x7ff8 << 48, (0x7ff9 << 48) + 1, TAG, TAG + 77, TAG - 1, u64::MAX, 1 << 63, 1.5f64.to_bits(), (-2.5f64).to_bits(), f64::INFINITY.to_bits(), f64::NEG_INFINITY.to_bits()];
    let inputs: Vec<Vec<u64>> = words.iter().map(|&w| vec![w]).collect();
    let warm = |f: &Function| f.layout.iter().filter(|b| !f.blocks[b.index()].cold && f.inst(f.terminator(**b).unwrap()).successors().len() == 2).count();
    assert_eq!(warm(&f), 7);
    for level in [OptLevel::Balanced, OptLevel::Speed] {
        let out = optimized(&f, level, &inputs);
        assert!(warm(&out) <= 3, "{out}");
    }
    let (out, changed) = same_after(&f, &inputs, |f| {
        let cfg = Cfg::new(f);
        super::flow::stronger_first(f, &cfg)
    });
    assert!(changed);
    assert_eq!(warm(&out), 3, "{out}");
}

#[test]
fn fast_final_bodies_remove_long_forwarding_chains_and_keep_branch_arguments() {
    let mut f = build(&[I32, I32, I32], &[I32], |b, a| {
        let join = b.create_block();
        let value = b.append_block_param(join, I32);
        let left = b.create_block();
        let right = b.create_block();
        b.brif(a[0], left, &[], right, &[]);
        for (start, arg) in [(left, a[1]), (right, a[2])] {
            b.switch_to_block(start);
            for _ in 0..160 {
                let next = b.create_block();
                b.jump(next, &[]);
                b.switch_to_block(next);
            }
            b.jump(join, &[arg]);
        }
        b.switch_to_block(join);
        b.ret(&[value]);
    });
    let old = f.clone();
    optimize_with_level(&mut f, OptLevel::Fast);
    verify::verify(&f).unwrap();
    assert!(f.layout.len() < 10);
    for args in [[0, 3, 5], [1, 5, 3], [2, 1, 9]] {
        assert_eq!(run(&f, &args), run(&old, &args));
    }
}
