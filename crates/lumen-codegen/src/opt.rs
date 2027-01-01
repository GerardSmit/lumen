//! Mid-level optimizations over SSA.
//!
//! [`optimize`] uses [`OptLevel::Balanced`]. The regular levels simplify the control-flow graph,
//! fold constants and guards, number values in dominance order, forward loads and
//! eliminate dead code. The policy controls loop transformations, scalar promotion,
//! range analysis, vectorization and code growth. Drivers can use [`optimize_verified`]
//! to check their input and share the first control-flow analysis with the pipeline.
//! A temporary [`Function::quick`] body at [`OptLevel::Fast`] only folds known
//! branches and discards unreachable blocks and dead instructions.

use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;
use lumen_common::fasthash::FastMap;
use std::rc::Rc;

mod alike;
mod apart;
mod carry;
mod choices;
mod flow;
mod gather;
pub(crate) mod induction;
pub(crate) mod integers;
mod halves;
mod lockstep;
mod offsets;
mod place;
pub use induction::narrow_float_counters;
pub(crate) mod memory;
mod ranges;
mod reload;
mod scalar;
mod sets;
mod stats;
mod sums;
mod thread;
#[cfg(test)]
mod tests;
mod turns;
mod vector;
mod words;
pub use words::WordCalls;
pub use stats::OptStats;

/// Lower word demands before handing the SSA graph to a native backend.
/// Guarded terms can introduce a diamond, invalidating the old graph.
pub fn lower_word_uses(f: &mut Function, cfg: Cfg) -> Cfg {
    if sums::joined(f, &cfg) { narrow_params(f); }
    // A checked index may have a dynamic upper bound. Its exactness
    // and unsigned bounds guards prove a full step fits in an I64.
    if f.layout.iter().skip(1).any(|b| f.blocks[b.index()].params.iter().any(|&p| f.value_type(p) == Type::F64))
        && f.insts.iter().any(|i| matches!(i, InstData::Convert { op: ConvOp::ToSintAny, to: Type::I64, .. })) {
        induction::follow_small_counters(f, &cfg);
    }
    if !f.insts.iter().any(|i| matches!(i, InstData::Convert { op: ConvOp::ToInt32Modulo, .. })) { return cfg; }
    let mut slot = Some(cfg);
    sums::low_bits(f, &mut slot);
    slot.unwrap_or_else(|| Cfg::new(f))
}

/// Cost policy for the shared SSA optimizer. This is independent of when a
/// frontend decides to compile, and of any subsequent LLVM optimization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OptLevel {
    /// Minimize compile latency. Skip loop rewrites and exit sinking.
    Fast,
    /// Normal JIT policy, including bounded unrolling and loop versioning.
    #[default]
    Balanced,
    /// Spend more compile time simplifying hot code.
    Speed,
    /// Native image policy. Never duplicate loops or sink into multiple exits.
    Size,
}

impl std::str::FromStr for OptLevel {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "fast" => Ok(Self::Fast),
            "balanced" => Ok(Self::Balanced),
            "speed" => Ok(Self::Speed),
            "size" => Ok(Self::Size),
            _ => Err("expected fast, balanced, speed or size"),
        }
    }
}

impl OptLevel {
    /// Process-wide override for VM and native image drivers. Explicit library
    /// calls remain deterministic. Read once so background jobs agree.
    pub fn configured_or(default: Self) -> Self {
        static LEVEL: std::sync::OnceLock<Option<OptLevel>> = std::sync::OnceLock::new();
        LEVEL
            .get_or_init(|| {
                let raw = std::env::var("LUMEN_OPT_LEVEL").ok()?;
                raw.parse()
                    .map_err(|why| eprintln!("ignoring LUMEN_OPT_LEVEL={raw:?}, {why}"))
                    .ok()
            })
            .unwrap_or(default)
    }
}

/// Times loops are versioned and their memory promoted, at most.
const LOOP_ROUNDS: usize = 3;

/// Optimize with the normal JIT policy.
pub fn optimize(func: &mut Function) {
    optimize_with_level(func, OptLevel::Balanced);
}

/// Optimize for compact code, without cloning loops.
pub fn optimize_for_size(func: &mut Function) {
    optimize_with_level(func, OptLevel::Size);
}

/// Run exactly one optimization pipeline. The optional diagnostic handle lets
/// an emitter report the final code size alongside the IR pass measurements.
pub fn optimize_with_level(func: &mut Function, level: OptLevel) -> OptStats {
    let simd128 = cfg!(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_feature = "simd128"
    ));
    optimize_for_target(func, level, simd128)
}

/// Cross-compilers specify whether the destination supports V128 operations.
/// On targets without them no scalar input is widened.
pub fn optimize_for_target(func: &mut Function, level: OptLevel, simd128: bool) -> OptStats {
    optimize_while(func, level, simd128, &|| true).expect("a pipeline that goes to its end")
}

/// [`optimize_for_target`] as long as the result is `wanted`, which is asked after every pass.
pub fn optimize_while(func: &mut Function, level: OptLevel, simd128: bool, wanted: &dyn Fn() -> bool) -> Option<OptStats> {
    let stats = pipeline(func, level, simd128, None, wanted, false)?;
    debug_assert!(
        crate::verify::verify(func).is_ok(),
        "{}",
        crate::verify::verify(func).unwrap_err()
    );
    Some(stats)
}

/// For drivers that validate generated IR. Reuse the initial dominance
/// analysis, then check the result against a freshly constructed CFG.
pub fn optimize_verified(
    func: &mut Function,
    level: OptLevel,
    simd128: bool,
) -> Result<OptStats, String> {
    checked_pipeline(func, level, simd128, &|| true, false)
}

/// Speculative native code. Keep the loop passes, but limit how much code
/// they duplicate and how long we polish a version that guards may replace.
/// Keep cancellation points and debug verification for this path too.
pub fn optimize_in_background(
    func: &mut Function,
    simd128: bool,
    wanted: &dyn Fn() -> bool,
) -> Result<OptStats, String> {
    if cfg!(debug_assertions) {
        checked_pipeline(func, OptLevel::Balanced, simd128, wanted, true)
    } else {
        pipeline(func, OptLevel::Balanced, simd128, None, wanted, true)
            .ok_or_else(|| "not wanted any more".to_string())
    }
}

fn checked_pipeline(
    func: &mut Function,
    level: OptLevel,
    simd128: bool,
    wanted: &dyn Fn() -> bool,
    brief: bool,
) -> Result<OptStats, String> {
    let cfg = crate::verify::verify_and_cfg(func).map_err(|e| format!("verify: {e}"))?;
    let stats = pipeline(func, level, simd128, Some(cfg), wanted, brief)
        .ok_or_else(|| "not wanted any more".to_string())?;
    crate::verify::verify(func).map_err(|e| format!("verify after optimize: {e}"))?;
    Ok(stats)
}

fn pipeline(
    func: &mut Function,
    level: OptLevel,
    simd128: bool,
    mut cfg: Option<Cfg>,
    wanted: &dyn Fn() -> bool,
    brief: bool,
) -> Option<OptStats> {
    let mut stats = stats::Stats::new(func, level);
    macro_rules! pass {
        ($name:literal, $expr:expr) => {{
            let result = $expr;
            #[cfg(debug_assertions)]
            if let Err(e) = crate::verify::verify(func) {
                panic!("{} after {}: {e}", func.name, $name);
            }
            stats.pass(func, $name);
            if !wanted() {
                return None;
            }
            result
        }};
    }
    let speed = matches!(level, OptLevel::Balanced | OptLevel::Speed);
    let fast = level == OptLevel::Fast;
    if fast && func.quick {
        // This body measures demand for an optimized successor. Remove
        // dead paths before lowering, without computing dominance or
        // solving for values across joins. The regular Fast policy still
        // applies to callers compiling their final version at that level.
        pass!("branches", {
            func.resolve_aliases();
            for k in 0..func.layout.len() {
                if let Some(t) = func.terminator(func.layout[k]) {
                    fold_branch(func, t, &[], None);
                }
            }
        });
        pass!("reachable", remove_unreachable(func));
        pass!("dce", dce(func));
        return Some(stats.finish());
    }
    let grow_to = crate::version::growth_limit(crate::version::live_insts(func), brief);
    // CFG and natural loops are valid until a pass changes an edge.
    pass!("reachable", keep_reachable(func, &mut cfg));
    if !fast && pass!("reducible", crate::reducible::split_entries_cached(func, &mut cfg)) {
        cfg = None;
    }
    if matches!(level, OptLevel::Speed | OptLevel::Size) {
        pass!("scalar", scalar::promote(func, &mut cfg));
    }
    pass!("invert", invert_negated_branches(func));
    pass!("params", simplify_params(func));
    if !fast {
        pass!("narrow", narrow_params(func));
    }
    pass!("gvn", gvn_cached(func, &mut cfg));
    // GVN invalidates cfg only after a terminator changes.
    let mut dirty = cfg.is_none() && pass!("reachable", keep_reachable(func, &mut cfg));
    dirty |= pass!("params", simplify_params(func));
    if speed && pass!("thread", thread::thread(func, &mut cfg)) {
        pass!("gvn", gvn_cached(func, &mut cfg));
        if cfg.is_none() {
            pass!("reachable", keep_reachable(func, &mut cfg));
        }
        pass!("params", simplify_params(func));
        dirty = true;
    }
    if !fast {
        dirty |= pass!("narrow", narrow_params(func));
        pass!("compact", compact(func, &mut cfg, &mut []));
        dirty |= speed && pass!("nests", crate::reducible::restore_nests(func, &mut cfg));
        let loops = pass!(
            "loops",
            !cfg.get_or_insert_with(|| Cfg::new(func))
                .natural_loops()
                .is_empty()
        );
        if speed && loops {
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            dirty |= pass!("counters", narrow_float_counters(func, graph));
            if pass!("integers", integers::keep_integers(func, &mut cfg, &[])) {
                pass!("gvn", gvn_cached(func, &mut cfg));
                if cfg.is_none() {
                    pass!("reachable", keep_reachable(func, &mut cfg));
                }
                pass!("params", simplify_params(func));
                dirty = true;
            }
        }
        if speed && loops && pass!("unroll", crate::unroll::unroll_cached(func, &mut cfg)) {
            pass!("params", simplify_params(func));
            pass!("gvn", gvn_cached(func, &mut cfg));
            if cfg.is_none() {
                pass!("reachable", keep_reachable(func, &mut cfg));
            }
            pass!("params", simplify_params(func));
            dirty = true;
        }
        if loops {
            // A load of what the iteration stored before takes the stored value, so that the
            // loop passes see where it comes from.
            let forwarded = speed && pass!("forward", forward_loads(func, &mut cfg, level));
            if speed && pass!("reload", reload::reload(func, &mut cfg)) | forwarded {
                pass!("gvn", gvn_cached(func, &mut cfg));
                if cfg.is_none() {
                    pass!("reachable", keep_reachable(func, &mut cfg));
                }
                pass!("params", simplify_params(func));
                dirty = true;
            }
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            crate::cfg::warm_only_ways(func, graph);
            dirty |= pass!("licm", crate::licm::licm_cached(func, &mut cfg));
            if speed {
                if pass!("choices", choices::hoist(func, &mut cfg)) {
                    dirty |= pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                }
                let mut copies = Vec::new();
                // What memory held is invariant once it is in values, which lets more loops be
                // versioned; their fast copies then promote what the slow paths kept in memory.
                for _ in 0..LOOP_ROUNDS {
                    let versioned = pass!(
                        "version",
                        crate::version::version_loops_cached(func, &mut cfg, &mut copies, grow_to)
                    );
                    // A fast version no longer joins its cold paths: what they reloaded is now
                    // invariant there.
                    if versioned {
                        // The passes below keep the arguments of reachable branches alone in step.
                        pass!("reachable", keep_reachable(func, &mut cfg));
                        pass!("params", simplify_params(func));
                        pass!("forward", forward_loads(func, &mut cfg, level));
                        if pass!("reload", reload::reload(func, &mut cfg)) {
                            pass!("forward", forward_loads(func, &mut cfg, level));
                        }
                        pass!("carry", carry::carry(func, &mut cfg));
                        pass!("params", simplify_params(func));
                        pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                        // Reads that nothing uses any more keep memory out of values.
                        pass!("dce", dce(func));
                        pass!("compact", compact(func, &mut cfg, &mut copies));
                    }
                    let mut promoted = pass!("promote", crate::promote::promote_loops(func, &mut cfg));
                    // Not before, as an iteration has fewer tests now. What the copies read by their
                    // number is invariant in the loop around them, for the next round.
                    promoted |= pass!("peel", crate::unroll::peel(func, &mut cfg));
                    let summed = pass!("sums", sums::test_terms(func, &mut cfg, false)) | pass!("low", sums::low_bits(func, &mut cfg));
                    if !promoted && !versioned && !summed {
                        break;
                    }
                    dirty = true;
                    // What a word holds decides guards on it, which then frees more to move.
                    for _ in 0..2 {
                        pass!("params", simplify_params(func));
                        pass!("gvn", gvn_cached(func, &mut cfg));
                        if cfg.is_none() {
                            pass!("reachable", keep_reachable(func, &mut cfg));
                        }
                        if !pass!("settle", crate::settle::settle_guards(func, &mut cfg, &copies)) {
                            break;
                        }
                        pass!("reachable", keep_reachable(func, &mut cfg));
                        pass!("params", simplify_params(func));
                        pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                    }
                    // Now, as the way past an inner loop is gone once a copy of the loop around it
                    // has made the tests that lead there.
                    if versioned && pass!("whole", induction::follow_whole_counters(func, &mut cfg, &copies)) {
                        pass!("gvn", gvn_cached(func, &mut cfg));
                        if cfg.is_none() {
                            pass!("reachable", keep_reachable(func, &mut cfg));
                        }
                        pass!("params", simplify_params(func));
                    }
                    if pass!("choices", choices::hoist(func, &mut cfg)) {
                        pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                    }
                    if !promoted {
                        break;
                    }
                }
                pass!("reachable", keep_reachable(func, &mut cfg));
                dirty |= pass!("unpack", unpack_params(func));
                // What nothing reads any more would still take numbers for floating-point ones.
                pass!("dce", dce(func));
                dirty |= pass!("doors", crate::unswitch::open_doors(func, &mut cfg, &mut copies));
                dirty |= pass!("whole", induction::follow_whole_counters(func, &mut cfg, &copies));
                dirty |= pass!("sums", sums::test_terms(func, &mut cfg, true));
                let graph = cfg.get_or_insert_with(|| Cfg::new(func));
                dirty |= pass!("small", induction::follow_small_counters(func, graph));
                dirty |= pass!("inner", integers::whole_starts(func, &mut cfg, &copies));
                if pass!("integers", integers::keep_integers(func, &mut cfg, &copies)) {
                    dirty = true;
                    // More of what a loop sums up are integers now.
                    pass!("low", sums::low_bits(func, &mut cfg));
                }
                dirty |= pass!("starts", integers::bound_starts(func, &mut cfg, &copies));
                let graph = cfg.get_or_insert_with(|| Cfg::new(func));
                dirty |= pass!("limits", induction::whole_limits(func, graph));
                dirty |= pass!("unswitch", crate::unswitch::unswitch(func, &mut cfg, &copies));
            }
        }
    }
    // Again when the rare ways are apart from the usual one, which knows more then, and when ways are gone.
    let mut copied = false;
    let mut threaded = false;
    // The short finish still forwards stores, removes unreachable paths,
    // numbers values and straightens branches. Repeating the expensive
    // loop and memory analyses pays off mostly after duplicating paths.
    let rounds = if brief { 1 } else { 3 };
    for round in 0..rounds {
        if round == 1 && speed {
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            pass!("warm", crate::cfg::warm_only_ways(func, graph));
            copied = pass!("apart", apart::apart(func, &mut cfg));
            threaded |= copied;
        }
        if round > 0 {
            if !std::mem::take(&mut threaded) {
                break;
            }
            dirty = true;
        }
        dirty |= pass!("forward", forward_loads(func, &mut cfg, level));
        if speed {
            pass!("reachable", keep_reachable(func, &mut cfg));
            dirty |= pass!("unpack", unpack_params(func));
        }
        // One address that was read twice is one value now, with what was stored there.
        if !brief && speed && pass!("reload", reload::reload(func, &mut cfg)) {
            dirty = true;
            pass!("forward", forward_loads(func, &mut cfg, level));
        }
        // Loops that no rare way comes back to any more write less.
        if copied && round == 1 && pass!("carry", carry::carry(func, &mut cfg)) {
            pass!("params", simplify_params(func));
            dirty = true;
        }
        if !brief && !fast {
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            let (seeds, changed) = pass!(
                "induction",
                induction::analyze(func, graph, level == OptLevel::Speed)
            );
            dirty |= changed;
            if pass!("ranges", ranges::simplify(func, graph, &seeds)) {
                dirty = true;
                // What replaced floating-point arithmetic was made where it was used.
                if speed {
                    pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                }
            }
        }
        if dirty && !fast {
            pass!("gvn", gvn_cached(func, &mut cfg));
            if cfg.is_none() {
                pass!("reachable", keep_reachable(func, &mut cfg));
            }
            pass!("params", simplify_params(func));
        }
        // What was decided left blocks behind that do nothing between the tests.
        if speed {
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            if !brief && pass!("alike", alike::alike(func, graph)) {
                pass!("gvn", gvn_cached(func, &mut cfg));
                if cfg.is_none() {
                    pass!("reachable", keep_reachable(func, &mut cfg));
                }
                pass!("params", simplify_params(func));
            }
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            pass!("warm", crate::cfg::warm_only_ways(func, graph));
            pass!("straight", flow::straighten(func, &mut cfg));
        }
        // Loops have their copies: what one of them passes on is constant now.
        if !brief && speed && pass!("implied", thread::drop_implied(func, &mut cfg)) | pass!("thread", thread::thread(func, &mut cfg)) {
            threaded = true;
            pass!("gvn", gvn_cached(func, &mut cfg));
            if cfg.is_none() {
                pass!("reachable", keep_reachable(func, &mut cfg));
            }
            pass!("params", simplify_params(func));
            // A copy may have a limit that its loop does not change any more.
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            pass!("warm", crate::cfg::warm_only_ways(func, graph));
            pass!("limits", induction::whole_limits(func, graph));
        }
    }
    pass!("given", use_given(func));
    if speed && pass!("offsets", offsets::share(func)) {
        pass!("gvn", gvn_cached(func, &mut cfg));
        if cfg.is_none() {
            pass!("reachable", keep_reachable(func, &mut cfg));
        }
    }
    if level == OptLevel::Speed && simd128 {
        pass!("vectorize", vector::vectorize(func));
    }
    if speed && func.layout.len() > 1 {
        let graph = cfg.get_or_insert_with(|| Cfg::new(func));
        if pass!("stronger", flow::stronger_first(func, graph)) {
            cfg = None;
        }
        pass!("numbers", memory::load_numbers(func));
        // What nothing reads would keep what it reads out of the exits.
        pass!("dce", dce(func));
        pass!("sink", sink_into_exits(func, &mut cfg));
        let graph = cfg.get_or_insert_with(|| Cfg::new(func));
        if pass!("lockstep", lockstep::one_counter(func, graph)) {
            pass!("dce", dce(func));
            pass!("sink", sink_into_exits(func, &mut cfg));
        }
    }
    // A final Fast body can have thousands of forwarding blocks after
    // guards fold. Reuse dominance from numbering when available. Quick
    // profiling bodies took the short path above and never come here.
    if func.layout.len() > 1 && (!fast || func.layout.len() >= 256) {
        let graph = cfg.get_or_insert_with(|| Cfg::new(func));
        pass!("flow", flow::simplify(func, graph, level));
        cfg = None;
    }
    if speed {
        pass!("halves", halves::low_sums(func));
    }
    pass!("dce", dce(func));
    if speed && pass!("gather", gather::gather(func, &mut cfg)) {
        pass!("reachable", keep_reachable(func, &mut cfg));
    }
    if speed {
        let graph = cfg.get_or_insert_with(|| Cfg::new(func));
        pass!("place", place::place(func, graph));
        pass!("tops", compare_tops(func));
        pass!("join", join_compares(func));
        pass!("invert", invert_negated_branches(func));
    }
    if !fast {
        pass!("compact", compact(func, &mut cfg, &mut []));
    }
    Some(stats.finish())
}

/// What still needs a number that was [known](ConvOp::ToSintWhole) to be an integer uses it as it was given,
/// not converted back.
fn use_given(func: &mut Function) {
    for b in func.layout.clone() {
        for k in 0..func.blocks[b.index()].insts.len() {
            let i = func.blocks[b.index()].insts[k];
            let InstData::Convert { op, to, arg } = *func.inst(i) else { continue };
            let given = match (op, to) {
                (ConvOp::FromSint, Type::F64) => func.whole_source(func.results(i)[0]),
                (ConvOp::Bitcast, Type::I64) => match func.def_of(arg) {
                    Some(&InstData::Convert { op: ConvOp::Bitcast, arg: word, .. }) => Some(func.resolve(word)),
                    _ => None,
                },
                _ => None,
            };
            if let Some(given) = given {
                let result = func.results(i)[0];
                func.replace_uses(result, given);
            }
        }
    }
    func.resolve_aliases();
}

/// The top bits of a word alone, only compared with constants, are shifted down: they and the constants
/// are small numbers then.
fn compare_tops(func: &mut Function) -> bool {
    func.resolve_aliases();
    let mut uses = vec![(0u32, 0u32); func.values.len()];
    let mut masked = Vec::new();
    for &i in func.layout.iter().flat_map(|b| &func.blocks[b.index()].insts) {
        func.inst(i).for_each_arg(|a| uses[a.index()].0 += 1);
        match *func.inst(i) {
            InstData::Binary { op: BinaryOp::Band, args: [x, m] } if func.value_type(x) == Type::I64 => {
                let Some(m) = const_of(func, m).filter(|&m| m != 0) else { continue };
                let k = m.trailing_zeros();
                if k >= 32 && m == u64::MAX << k {
                    masked.push((i, x, k));
                }
            }
            InstData::IntCmp { cc: IntCC::Eq | IntCC::Ne, args: [x, y] } => {
                if const_of(func, y).is_some_and(|y| y as u32 == 0) {
                    uses[x.index()].1 += 1;
                }
            }
            _ => {}
        }
    }
    masked.retain(|&(i, ..)| {
        let (all, compared) = uses[func.results(i)[0].index()];
        all == compared
    });
    if masked.is_empty() {
        return false;
    }
    let mut constants = Constants::default();
    let mut by: Vec<u32> = vec![0; func.values.len()];
    for &(i, x, k) in &masked {
        by[func.results(i)[0].index()] = k;
        let k = constants.get(func, Type::I64, k.into());
        func.insts[i.index()] = InstData::Binary { op: BinaryOp::Ushr, args: [x, k] };
    }
    for b in func.layout.clone() {
        for at in 0..func.blocks[b.index()].insts.len() {
            let i = func.blocks[b.index()].insts[at];
            let InstData::IntCmp { cc, args: [x, y] } = *func.inst(i) else { continue };
            let Some(&k) = by.get(x.index()).filter(|&&k| k != 0) else { continue };
            let Some(c) = const_of(func, y) else { continue };
            // One with lower bits set is no word's top.
            func.insts[i.index()] = if c.trailing_zeros() < k {
                const_data(Type::I32, (cc == IntCC::Ne).into())
            } else {
                InstData::IntCmp { cc, args: [x, constants.get(func, Type::I64, c >> k)] }
            };
        }
    }
    constants.insert(func);
    true
}

/// `x == a | x == b` and `x != a & x != b`, with `a` and `b` one bit apart and nothing else reading
/// either, is one comparison of `x` with that bit set. (Late, as what each of the two says of `x` is
/// lost.)
fn join_compares(func: &mut Function) -> bool {
    func.resolve_aliases();
    let mut uses = vec![0u8; func.values.len()];
    for &i in func.layout.iter().flat_map(|b| &func.blocks[b.index()].insts) {
        func.inst(i).for_each_arg(|a| uses[a.index()] = uses[a.index()].saturating_add(1));
    }
    let mut constants = Constants::default();
    let mut changed = false;
    for b in func.layout.clone() {
        let mut at = 0;
        while at < func.blocks[b.index()].insts.len() {
            let inst = func.blocks[b.index()].insts[at];
            at += 1;
            let InstData::Binary { op, args } = *func.inst(inst) else { continue };
            let equal = match op {
                BinaryOp::Bor => IntCC::Eq,
                BinaryOp::Band => IntCC::Ne,
                _ => continue,
            };
            let part = |v: Value| match func.values[v.index()].def {
                ValueDef::Result(i, 0) if uses[v.index()] == 1 => match *func.inst(i) {
                    InstData::IntCmp { cc, args: [x, y] } if cc == equal => {
                        const_of(func, y).map(|c| (x, c)).or_else(|| const_of(func, x).map(|c| (y, c)))
                    }
                    _ => None,
                },
                _ => None,
            };
            let (Some((x, a)), Some((y, c))) = (part(args[0]), part(args[1])) else { continue };
            if x != y || (a ^ c).count_ones() != 1 {
                continue;
            }
            let ty = func.value_type(x);
            let (bit, both) = (constants.get(func, ty, a ^ c), constants.get(func, ty, a | c));
            let set = func.make_inst(InstData::Binary { op: BinaryOp::Bor, args: [x, bit] });
            func.blocks[b.index()].insts.insert(at - 1, set);
            at += 1;
            func.insts[inst.index()] = InstData::IntCmp { cc: equal, args: [func.results(set)[0], both] };
            changed = true;
        }
    }
    constants.insert(func);
    if changed {
        dce(func);
    }
    changed
}

/// [`Function::compact`], with the loop copies made so far.
fn compact(func: &mut Function, cfg: &mut Option<Cfg>, copies: &mut [crate::version::Fast]) {
    if func.compact(copies.iter_mut().flat_map(|c| [&mut c.header, &mut c.fail, &mut c.slow])) {
        *cfg = None;
    }
}

/// `brif (b ^ 1), T, E` and `brif (b == 0), T, E` on a 0/1 value `b` become `brif b, E, T`, so backends
/// can branch on the flags that produced `b` (compares, an overflow flag) instead of materializing it.
/// The edge set is unchanged; only the successor order is.
pub fn invert_negated_branches(func: &mut Function) -> bool {
    let is_bool = |func: &Function, v: Value| match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, n) => match func.inst(i) {
            InstData::IntCmp { .. } | InstData::FloatCmp { .. } => n == 0,
            InstData::Unary {
                op: UnaryOp::Eqz, ..
            } => n == 0,
            InstData::CheckedBinary { .. } => n == 1,
            _ => is_truth(func, v, 4),
        },
        _ => false,
    };
    let mut changed = false;
    for &b in &func.layout {
        let Some(t) = func.terminator(b) else { continue };
        let InstData::Brif { cond, .. } = *func.inst(t) else { continue };
        let ValueDef::Result(x, 0) = func.values[func.resolve(cond).index()].def else {
            continue;
        };
        let inner = match *func.inst(x) {
            InstData::Binary { op: BinaryOp::Bxor, args: [l, r] } => match (const_of(func, l), const_of(func, r)) {
                (_, Some(1)) if is_bool(func, l) => l,
                (Some(1), _) if is_bool(func, r) => r,
                _ => continue,
            },
            ref test => match tested_truth(func, test) {
                Some((b, false)) => b,
                _ => continue,
            },
        };
        if let InstData::Brif { cond, then, else_, odds } = &mut func.insts[t.index()] {
            *cond = inner;
            std::mem::swap(then, else_);
            *odds = odds.flipped();
            changed = true;
        }
    }
    changed
}

/// [`remove_unreachable`] by `cfg`, which describes `func` afterwards.
fn keep_reachable(func: &mut Function, cfg: &mut Option<Cfg>) -> bool {
    let graph = cfg.get_or_insert_with(|| Cfg::new(func));
    let before = func.layout.len();
    func.layout.retain(|&b| graph.is_reachable(b));
    func.layout.len() != before
}

/// Drop blocks the entry cannot reach; whether any went.
pub fn remove_unreachable(func: &mut Function) -> bool {
    let seen = crate::cfg::reachable(func);
    if func.layout.iter().all(|b| seen[b.index()]) {
        return false;
    }
    func.layout.retain(|b| seen[b.index()]);
    true
}

/// A single incoming conditional edge implies the tested value for the whole
/// dominated subtree. The CFG deduplicates successors, so a branch that sends
/// different arguments to the same block does not establish a condition.
fn incoming_condition(func: &Function, cfg: &Cfg, b: Block) -> Option<(Value, bool)> {
    let &[pred] = &cfg.preds[b.index()] else { return None };
    if b == func.entry() {
        return None;
    }
    let InstData::Brif { cond, then, else_, .. } = func.inst(func.terminator(pred)?) else {
        return None;
    };
    let taken = then.block == b;
    (taken != (else_.block == b)).then_some((*cond, taken))
}

/// The branch edges into every block with parameters as (terminator, successor slot).
struct Incoming {
    offsets: Vec<u32>,
    edges: Vec<(Inst, u32)>,
}

impl Incoming {
    fn of(&self, b: Block) -> &[(Inst, u32)] {
        &self.edges[self.offsets[b.index()] as usize..self.offsets[b.index() + 1] as usize]
    }
}

fn incoming_all(func: &Function) -> Incoming {
    let mut offsets = vec![0u32; func.blocks.len() + 1];
    let mut passing = Vec::with_capacity(func.layout.len().min(64));
    for &b in &func.layout {
        let Some(&t) = func.blocks[b.index()].insts.last() else { continue };
        for (slot, c) in func.inst(t).successors().iter().enumerate() {
            if !c.args.is_empty() {
                offsets[c.block.index()] += 1;
                passing.push((c.block, t, slot as u32));
            }
        }
    }
    // Turn the counts into end offsets, then fill backwards to leave the
    // start offsets. Keep edge order without walking the terminators again.
    let mut total = 0u32;
    for offset in &mut offsets {
        total += *offset;
        *offset = total;
    }
    let mut edges = vec![(Inst(0), 0u32); passing.len()];
    for (b, t, slot) in passing.into_iter().rev() {
        let start = &mut offsets[b.index()];
        *start -= 1;
        edges[*start as usize] = (t, slot);
    }
    Incoming { offsets, edges }
}

/// Remove the parameters of `block` flagged in `drop` and the matching argument on each of its
/// incoming `edges`.
fn remove_params(func: &mut Function, block: Block, drop: &[bool], edges: &[(Inst, u32)]) {
    let keep = |i: usize| !drop[i];
    for &(t, slot) in edges {
        let args = &mut func.insts[t.index()].successor_mut(slot as usize).args;
        let mut i = 0;
        args.retain(|_| {
            i += 1;
            keep(i - 1)
        });
    }
    let mut i = 0;
    func.blocks[block.index()].params.retain(|_| {
        i += 1;
        keep(i - 1)
    });
    for (i, &p) in func.blocks[block.index()].params.iter().enumerate() {
        if let ValueDef::Param(_, n) = &mut func.values[p.index()].def {
            *n = i as u32;
        }
    }
}

/// Replace parameters that always hold one other value by that value: those whose every incoming
/// argument is it, and groups that only pass it to each other (what a loop, and those around it,
/// carry unchanged).
pub fn simplify_params(func: &mut Function) -> bool {
    let entry = func.entry();
    let work: Vec<Block> = func
        .layout
        .iter()
        .copied()
        .filter(|&b| b != entry && !func.blocks[b.index()].params.is_empty())
        .collect();
    if work.is_empty() {
        return false;
    }
    let incoming = incoming_all(func);
    let mut found = SameParams::new(func, &work, &incoming);
    let open = found.undecided();
    if open.is_empty() {
        return false;
    }
    found.solve(&open, 0);
    let is = found.is;
    let mut any_change = false;
    let mut drop: Vec<bool> = Vec::new();
    let mut at = 0;
    for &b in &work {
        let n = func.blocks[b.index()].params.len();
        drop.clear();
        drop.extend(func.blocks[b.index()].params.iter().enumerate().map(|(i, &v)| is[at + i] != v));
        if drop.contains(&true) {
            for i in (0..n).filter(|&i| drop[i]) {
                func.replace_uses(func.blocks[b.index()].params[i], is[at + i]);
            }
            remove_params(func, b, &drop, incoming.of(b));
            any_change = true;
        }
        at += n;
    }
    if any_change {
        func.resolve_aliases();
    }
    any_change
}

/// What [`simplify_params`] knows of the parameters, numbered in block order. Groups of parameters
/// that pass values to each other are looked at after what they are given from outside.
struct SameParams {
    /// The value each parameter always holds: itself while no other is known.
    is: Vec<Value>,
    /// By parameter: where its first argument is in `args`, how far apart they are, and how many.
    given: Vec<(u32, u32, u32)>,
    /// The arguments, one edge after the other: values, or numbers of parameters with [`PARAM`].
    args: Vec<u32>,
    /// By parameter: the set being looked at that it is in, 0 for none.
    set: Vec<u32>,
    sets: u32,
    /// By parameter, within its set: the order it was reached in, from 1.
    order: Vec<u32>,
    low: Vec<u32>,
}

const PARAM: u32 = 1 << 31;

/// Groups within groups that are looked at, at most.
const MAX_GROUPS: usize = 16;

impl SameParams {
    fn new(func: &Function, work: &[Block], incoming: &Incoming) -> SameParams {
        let n = work.iter().map(|b| func.blocks[b.index()].params.len()).sum::<usize>();
        let mut is = Vec::with_capacity(n);
        for &b in work { is.extend_from_slice(&func.blocks[b.index()].params); }
        let mut number = vec![0u32; func.values.len()];
        for (n, p) in is.iter().enumerate() {
            number[p.index()] = n as u32 + 1;
        }
        let mut given = Vec::with_capacity(n);
        let mut args = Vec::with_capacity(2 * n);
        for &b in work {
            let (n, edges) = (func.blocks[b.index()].params.len() as u32, incoming.of(b));
            given.extend((0..n).map(|i| (args.len() as u32 + i, n, edges.len() as u32)));
            for &(t, slot) in edges {
                args.extend(func.inst(t).successors()[slot as usize].args.iter().map(|&a| {
                    let a = func.resolve(a);
                    match number[a.index()] {
                        0 => a.0,
                        n => (n - 1) | PARAM,
                    }
                }));
            }
        }
        SameParams { is, given, args, set: vec![0; n], sets: 0, order: Vec::new(), low: Vec::new() }
    }

    /// The parameters that do not plainly hold different values: two that are none of a parameter, or
    /// one of a parameter that does.
    fn undecided(&mut self) -> Vec<u32> {
        let mut open: Vec<u32> = (0..self.given.len() as u32).collect();
        for _ in 0..3 {
            let before = open.len();
            open.retain(|&p| {
                let (start, step, count) = self.given[p as usize];
                let mut same = u32::MAX;
                for k in 0..count {
                    let a = self.args[(start + k * step) as usize];
                    if a == same || a == p | PARAM || a & PARAM != 0 && self.set[(a & !PARAM) as usize] == 0 {
                        continue;
                    }
                    if same != u32::MAX {
                        self.set[p as usize] = 1;
                        return false;
                    }
                    same = a;
                }
                true
            });
            if open.len() == before {
                break;
            }
        }
        self.sets = 1;
        open
    }

    /// The number of the parameter the argument `a` is when it is in `set`.
    fn inside(&self, a: u32, set: u32) -> Option<u32> {
        (a & PARAM != 0 && self.set[(a & !PARAM) as usize] == set).then_some(a & !PARAM)
    }

    /// Strongly connected groups of `members`, those they take values from first (Tarjan).
    fn solve(&mut self, members: &[u32], deep: usize) {
        self.sets += 1;
        let set = self.sets;
        self.order.resize(self.is.len(), 0);
        self.low.resize(self.is.len(), 0);
        for &p in members {
            self.set[p as usize] = set;
            self.order[p as usize] = 0;
        }
        let mut reached = 0;
        let mut open: Vec<u32> = Vec::new();
        let mut path: Vec<(u32, u32)> = Vec::new();
        for &root in members {
            if self.order[root as usize] != 0 || self.set[root as usize] != set {
                continue;
            }
            path.push((root, 0));
            while let Some(&mut (p, ref mut next)) = path.last_mut() {
                let at = p as usize;
                if self.order[at] == 0 {
                    reached += 1;
                    self.order[at] = reached;
                    self.low[at] = reached;
                    open.push(p);
                }
                let (k, (start, step, count)) = (*next, self.given[at]);
                if k < count {
                    *next += 1;
                    if let Some(q) = self.inside(self.args[(start + k * step) as usize], set) {
                        match self.order[q as usize] {
                            0 => path.push((q, 0)),
                            o => self.low[at] = self.low[at].min(o),
                        }
                    }
                    continue;
                }
                path.pop();
                if let Some(&(parent, _)) = path.last() {
                    self.low[parent as usize] = self.low[parent as usize].min(self.low[at]);
                }
                if self.low[at] == self.order[at] {
                    let start = open.iter().rposition(|&q| q == p).unwrap_or(0);
                    self.settle(&open[start..], deep);
                    open.truncate(start);
                }
            }
        }
    }

    /// One group; what it is given from outside is known.
    fn settle(&mut self, group: &[u32], deep: usize) {
        self.sets += 1;
        let set = self.sets;
        for &p in group {
            self.set[p as usize] = set;
        }
        let mut same: Option<Value> = None;
        let mut one = true;
        let mut within: Vec<u32> = Vec::new();
        for &p in group {
            let mut outside = false;
            let (start, step, count) = self.given[p as usize];
            for k in 0..count {
                let a = self.args[(start + k * step) as usize];
                if self.inside(a, set).is_some() {
                    continue;
                }
                outside = true;
                let v = if a & PARAM != 0 { self.is[(a & !PARAM) as usize] } else { Value(a) };
                one &= *same.get_or_insert(v) == v;
            }
            if !outside {
                within.push(p);
            }
        }
        for &p in group {
            self.set[p as usize] = 0;
        }
        match same {
            Some(v) if one => {
                for &p in group {
                    self.is[p as usize] = v;
                }
            }
            // Those given values from outside differ; the others may still pass on one of them.
            Some(_) if !within.is_empty() && deep < MAX_GROUPS => self.solve(&within, deep + 1),
            _ => {}
        }
    }
}

/// Whether `v` is the sign, exponent and top fraction bits of a converted integer, the sign
/// cleared or not: the bound on it with the sign cleared.
fn converted_top_bits(func: &Function, v: Value) -> Option<u64> {
    // An I64 or U64 is at most 2^64 away from zero.
    const MOST: u64 = (1023 + 64) << 4 | 15;
    let made = |v: Value| match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, 0) => Some(func.inst(i)),
        _ => None,
    };
    let &InstData::Binary { op: BinaryOp::Band, args: [a, b] } = made(v)? else { return None };
    let (top, mask) = if const_of(func, b).is_some() { (a, const_of(func, b)?) } else { (b, const_of(func, a)?) };
    let &InstData::Binary { op: BinaryOp::Ushr, args: [word, by] } = made(top)? else { return None };
    let &InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg } = made(word)? else { return None };
    (mask == 0x7fff && const_of(func, by) == Some(48) && func.value_type(arg) == Type::F64 && func.is_int_to_float(arg))
        .then_some(MOST)
}

/// Comparisons whose outcome is fixed because an operand comes from an integer conversion:
/// `x == x` / `x != x` on a non-NaN, a test for the -0.0 bit pattern, and an upper bound on the
/// exponent no integer reaches.
fn fold_int_float_compare(func: &Function, data: &InstData) -> Option<u64> {
    // No integer converts to minus zero, a fraction, a NaN or more than 2^64.
    let no_integer = |bits: u64| {
        let x = f64::from_bits(bits);
        x.fract() != 0.0 || x.abs() > 18446744073709551616.0 || bits == (-0.0f64).to_bits()
    };
    match data {
        InstData::FloatCmp {
            cc: cc @ (FloatCC::Eq | FloatCC::Ne),
            args: [a, b],
        } if func.resolve(*a) == func.resolve(*b) && func.is_int_to_float(*a) => {
            Some((*cc == FloatCC::Eq) as u64)
        }
        InstData::IntCmp {
            cc: cc @ (IntCC::Ule | IntCC::Ult | IntCC::Ugt | IntCC::Uge),
            args: [a, b],
        } => {
            let limit = const_of(func, *b)?;
            (converted_top_bits(func, *a)? < limit).then_some(matches!(cc, IntCC::Ule | IntCC::Ult) as u64)
        }
        InstData::IntCmp {
            cc: cc @ (IntCC::Eq | IntCC::Ne),
            args: [a, b],
        } => {
            let other = match (const_of(func, *a), const_of(func, *b)) {
                (None, Some(k)) if func.value_type(*a) == Type::I64 && no_integer(k) => *a,
                (Some(k), None) if func.value_type(*b) == Type::I64 && no_integer(k) => *b,
                _ => return None,
            };
            let ValueDef::Result(inst, 0) = func.values[func.resolve(other).index()].def else {
                return None;
            };
            match *func.inst(inst) {
                InstData::Convert {
                    op: ConvOp::Bitcast,
                    to: Type::I64,
                    arg,
                } if func.value_type(arg) == Type::F64 && func.is_int_to_float(arg) => {
                    Some((*cc == IntCC::Ne) as u64)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Operand of a float comparison that is exactly an int32: its I32 source or an integral
/// constant in range.
#[derive(Clone, Copy)]
enum ExactI32 {
    Value(Value),
    Imm(i32),
}

fn exact_i32_operand(func: &Function, v: Value) -> Option<ExactI32> {
    if let Some(x) = func.exact_i32_source(v) {
        return Some(ExactI32::Value(x));
    }
    let f = f64::from_bits(const_of(func, v).filter(|_| func.value_type(v) == Type::F64)?);
    (f.fract() == 0.0 && f >= i32::MIN as f64 && f <= i32::MAX as f64)
        .then_some(ExactI32::Imm(f as i32))
}

/// `FloatCmp` of two exact int32s as the equivalent signed `IntCmp`; at least one side must
/// be an int32 conversion, constant-only compares are left to constant folding.
fn int_compare_of_float_compare(
    func: &Function,
    data: &InstData,
) -> Option<(IntCC, ExactI32, ExactI32)> {
    let InstData::FloatCmp { cc, args: [a, b] } = data else {
        return None;
    };
    let (a, b) = (exact_i32_operand(func, *a)?, exact_i32_operand(func, *b)?);
    if matches!((&a, &b), (ExactI32::Imm(_), ExactI32::Imm(_))) {
        return None;
    }
    Some((signed_float_condition(*cc), a, b))
}

fn signed_float_condition(cc: FloatCC) -> IntCC {
    match cc {
        FloatCC::Eq => IntCC::Eq,
        FloatCC::Ne => IntCC::Ne,
        FloatCC::Lt => IntCC::Slt,
        FloatCC::Le => IntCC::Sle,
        FloatCC::Gt => IntCC::Sgt,
        FloatCC::Ge => IntCC::Sge,
    }
}

/// The value of `e`, inserting an I32 constant before the instruction at `at - 1` of `block`.
fn materialize_i32(func: &mut Function, block: Block, at: &mut usize, e: ExactI32) -> Value {
    match e {
        ExactI32::Value(v) => v,
        ExactI32::Imm(imm) => {
            let c = func.make_inst(InstData::Iconst {
                ty: Type::I32,
                imm: imm as i64,
            });
            func.blocks[block.index()].insts.insert(*at - 1, c);
            *at += 1;
            func.results(c)[0]
        }
    }
}

/// Choose the representation after SSA construction. Forwarding parameters
/// (including mutually recursive ones) inherit every incoming definition.
/// Widen only for readers outside the integer computation.
pub fn narrow_params(func: &mut Function) -> bool {
    use ConvOp::{FromSint, FromUint};
    use words::{origin, FLOAT, SIGNED, UNSIGNED, WIDE};
    let entry = func.entry();
    let work: Vec<_> = func.layout.iter().copied().filter(|&b| {
        b != entry && func.blocks[b.index()].params.iter().any(|&v| func.value_type(v) == Type::F64)
    }).collect();
    if work.is_empty() { return false; }
    let incoming = incoming_all(func);
    let mut kinds = vec![0u8; func.values.len()];
    let mut links = FastMap::<Value, Vec<Value>>::default();
    let mut pending = Vec::new();
    for &b in &work {
        for (k, &p) in func.blocks[b.index()].params.iter().enumerate() {
            if func.value_type(p) != Type::F64 { continue; }
            let mut kind = 0;
            for &(t, slot) in incoming.of(b) {
                let v = func.resolve(func.inst(t).successors()[slot as usize].args[k]);
                match func.values[v.index()].def {
                    ValueDef::Param(from, _) if from != entry => {
                        if v != p { links.entry(v).or_default().push(p); }
                    }
                    _ => kind |= origin(func, v),
                }
            }
            if kind != 0 {
                kinds[p.index()] = kind;
                pending.push(p);
            }
        }
    }
    for unseeded in [false, true] {
        // A dead cycle with no outside definition can feed a reachable join
        // until unreachable blocks have been pruned.
        if unseeded {
            for &p in links.keys() {
                if kinds[p.index()] == 0 { kinds[p.index()] = FLOAT; pending.push(p); }
            }
        }
        while let Some(p) = pending.pop() {
            let kind = kinds[p.index()];
            for &q in links.get(&p).into_iter().flatten() {
                let other = &mut kinds[q.index()];
                if *other & kind != kind {
                    *other |= kind;
                    pending.push(q);
                }
            }
        }
    }
    let low = if kinds.iter().any(|&kind| kind & FLOAT != 0 && kind & (SIGNED | UNSIGNED) != 0) {
        words::low_only(func, &incoming)
    } else { Vec::new() };
    let mut held = FastMap::default();
    for &b in &work {
        for k in 0..func.blocks[b.index()].params.len() {
            let p = func.blocks[b.index()].params[k];
            let kind = kinds[p.index()];
            let only_word = kind & (SIGNED | UNSIGNED) != 0 && low.get(p.index()) == Some(&true);
            if kind == 0 || kind & FLOAT != 0 && !only_word { continue; }
            let wide = !only_word && (kind & WIDE != 0 || kind & SIGNED != 0 && kind & UNSIGNED != 0);
            let ty = if wide { Type::I64 } else { Type::I32 };
            let op = if !wide && kind & UNSIGNED != 0 { FromUint } else { FromSint };
            held.insert(p, (func.append_block_param(b, ty), op));
        }
    }
    if held.is_empty() { return false; }
    let mut predecessors = None;
    let mut constants = Constants::default();
    let mut replace = Vec::new();
    for b in work {
        let params = func.blocks[b.index()].params.clone();
        let mut drop = vec![false; params.len()];
        for (k, &p) in params.iter().enumerate() {
            let Some(&(word, op)) = held.get(&p) else { continue };
            let ty = func.value_type(word);
            for &(t, slot) in incoming.of(b) {
                let v = func.resolve(func.inst(t).successors()[slot as usize].args[k]);
                let mut convert = |func: &mut Function, op, arg| {
                    let ext = func.make_inst(InstData::Convert { op, to: ty, arg });
                    let sources = predecessors.get_or_insert_with(|| func.layout.iter().copied()
                        .filter_map(|b| Some((func.terminator(b)?, b))).collect::<FastMap<_, _>>());
                    let block = sources[&t];
                    let insts = &mut func.blocks[block.index()].insts;
                    insts.insert(insts.len() - 1, ext);
                    func.results(ext)[0]
                };
                let arg = if let Some(n) = integers::exact_const(func, v) {
                    constants.get(func, ty, n as u64)
                } else if ty == Type::I32 {
                    // A wide integer must still round to double first.
                    held.get(&v).map(|p| p.0).filter(|&w| func.value_type(w) == ty)
                        .or_else(|| func.i32_roundtrip(v, ConvOp::ToInt32Modulo))
                        .unwrap_or_else(|| convert(func, ConvOp::ToInt32Modulo, v))
                } else {
                    let (arg, from) = held.get(&v).copied().unwrap_or_else(|| {
                        let ValueDef::Result(i, 0) = func.values[v.index()].def else { unreachable!() };
                        let InstData::Convert { arg, op, .. } = *func.inst(i) else { unreachable!() };
                        (arg, op)
                    });
                    if func.value_type(arg) == ty { arg } else {
                        let op = if from == FromUint { ConvOp::Uext } else { ConvOp::Sext };
                        convert(func, op, arg)
                    }
                };
                func.insts[t.index()].successor_mut(slot as usize).args.push(arg);
            }
            drop[k] = true;
            let widen = func.make_inst(InstData::Convert { op, to: Type::F64, arg: word });
            func.blocks[b.index()].insts.insert(0, widen);
            replace.push((p, func.results(widen)[0]));
        }
        if drop.contains(&true) { remove_params(func, b, &drop, incoming.of(b)); }
    }
    constants.insert(func);
    for (p, value) in replace { func.replace_uses(p, value); }
    func.resolve_aliases();
    true
}

/// Carry an I64 block parameter that is only ever taken for the bits of an F64, and is given
/// those of one, as that F64.
fn unpack_params(func: &mut Function) -> bool {
    let entry = func.entry();
    let mut fits = vec![false; func.values.len()];
    let mut any = false;
    for &b in func.layout.iter().filter(|&&b| b != entry) {
        for &p in &func.blocks[b.index()].params {
            fits[p.index()] = func.value_type(p) == Type::I64;
            any |= fits[p.index()];
        }
    }
    if !any {
        return false;
    }
    func.resolve_aliases();
    let bits_of = |func: &Function, v: Value| match func.values[v.index()].def {
        ValueDef::Result(i, 0) => match *func.inst(i) {
            InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg } if func.value_type(arg) == Type::F64 => Some(arg),
            _ => None,
        },
        _ => None,
    };
    let incoming = incoming_all(func);
    // What reads the bits out again gains nothing where none are put in.
    for &b in &func.layout {
        for (k, &p) in func.blocks[b.index()].params.iter().enumerate() {
            fits[p.index()] &= incoming
                .of(b)
                .iter()
                .any(|&(t, slot)| bits_of(func, func.inst(t).successors()[slot as usize].args[k]).is_some());
        }
    }
    loop {
        let mut changed = false;
        for &b in &func.layout {
            for &i in &func.blocks[b.index()].insts {
                match func.inst(i) {
                    InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, .. } => {}
                    d @ (InstData::Jump { .. } | InstData::Brif { .. }) => {
                        for c in d.successors() {
                            for (&a, &p) in c.args.iter().zip(&func.blocks[c.block.index()].params) {
                                changed |= fits[a.index()] && !fits[p.index()];
                                fits[a.index()] &= fits[p.index()];
                            }
                        }
                    }
                    d => d.for_each_arg(|a| changed |= std::mem::take(&mut fits[a.index()])),
                }
            }
        }
        if !changed {
            break;
        }
    }
    let mut twins: FastMap<Value, Value> = FastMap::default();
    let blocks = func.layout.clone();
    for &b in &blocks {
        for p in func.blocks[b.index()].params.clone() {
            if fits[p.index()] {
                let twin = func.append_block_param(b, Type::F64);
                twins.insert(p, twin);
            }
        }
    }
    if twins.is_empty() {
        return false;
    }
    let mut constants = Constants::default();
    let home: FastMap<Inst, Block> = blocks.iter().filter_map(|&b| Some((func.terminator(b)?, b))).collect();
    for &b in &blocks {
        let old = func.blocks[b.index()].params.clone();
        for k in old.iter().enumerate().filter(|(_, p)| twins.contains_key(p)).map(|(k, _)| k) {
            for &(t, slot) in incoming.of(b) {
                let a = func.inst(t).successors()[slot as usize].args[k];
                let arg = if let Some(&twin) = twins.get(&a) {
                    twin
                } else if let Some(x) = bits_of(func, a) {
                    x
                } else if let Some(bits) = const_of(func, a) {
                    constants.get(func, Type::F64, bits)
                } else {
                    let cast = func.make_inst(InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, arg: a });
                    let body = &mut func.blocks[home[&t].index()].insts;
                    body.insert(body.len() - 1, cast);
                    func.results(cast)[0]
                };
                func.insts[t.index()].successor_mut(slot as usize).args.push(arg);
            }
        }
    }
    for &b in &blocks {
        for i in func.blocks[b.index()].insts.clone() {
            if let InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, arg } = *func.inst(i) {
                if let Some(&twin) = twins.get(&arg) {
                    func.replace_uses(func.results(i)[0], twin);
                    func.blocks[b.index()].insts.retain(|&j| j != i);
                }
            }
        }
    }
    for &b in &blocks {
        let drop: Vec<bool> = func.blocks[b.index()].params.iter().map(|p| twins.contains_key(p)).collect();
        if drop.iter().any(|&d| d) {
            remove_params(func, b, &drop, incoming.of(b));
        }
    }
    constants.insert(func);
    func.resolve_aliases();
    true
}

// Both callers collect deletions in block order. A linear merge avoids
// scanning a large block's removal list once for every instruction.
fn remove_in_order(insts: &mut InstList, mut removed: &[Inst]) {
    if !removed.is_empty() {
        insts.retain(|i| {
            if removed.first() == Some(i) {
                removed = &removed[1..];
                false
            } else {
                true
            }
        });
        debug_assert!(removed.is_empty());
    }
}

/// Memory contents known at a program point: the value a load of `kind` at `addr + offset` yields.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Known {
    addr: Value,
    offset: i64,
    kind: MemKind,
    value: Value,
    class: AliasClass,
    /// Never written while the function runs: survives every store and call.
    readonly: bool,
}

/// The most contents that are known at once, and in code that runs a lot.
const KNOWN_CAP: usize = 32;
const KNOWN_MOST: usize = 128;

/// Most blocks pass their predecessor's snapshot through unchanged.
/// When they diverge, reuse one discarded snapshot as scratch. It
/// belongs to this pass and never holds more than the forwarding cap.
struct Snapshots {
    limit: usize,
    spare: Option<Rc<Vec<Known>>>,
}

impl Snapshots {
    fn recycle(&mut self, mut facts: Rc<Vec<Known>>) {
        if let Some(data) = Rc::get_mut(&mut facts) {
            data.clear();
            self.spare = Some(facts);
        }
    }

    fn push(&mut self, facts: &mut Rc<Vec<Known>>, fact: Known) {
        let full = facts.len() == self.limit;
        if let Some(data) = Rc::get_mut(facts) {
            if full {
                data.remove(0);
            }
            data.push(fact);
            return;
        }
        // A clone immediately followed by a push would allocate twice.
        let mut next = self.spare.take().unwrap_or_default();
        let data = Rc::make_mut(&mut next);
        let kept = &facts[usize::from(full)..];
        data.reserve(kept.len() + 1);
        data.extend_from_slice(kept);
        data.push(fact);
        *facts = next;
    }

    /// Test each fact exactly once, in order. Even a shared snapshot
    /// stays shared until its first rejection.
    fn retain(&mut self, facts: &mut Rc<Vec<Known>>, mut keep: impl FnMut(&Known) -> bool) {
        if let Some(data) = Rc::get_mut(facts) {
            data.retain(keep);
            return;
        }
        let Some(first) = facts.iter().position(|e| !keep(e)) else { return };
        let mut next = self.spare.take().unwrap_or_default();
        let data = Rc::make_mut(&mut next);
        data.reserve(facts.len());
        data.extend_from_slice(&facts[..first]);
        data.extend(facts[first + 1..].iter().copied().filter(keep));
        *facts = next;
    }
}

/// `bits` after storing and reloading through the narrow `kind`.
fn through_memory(kind: MemKind, bits: u64) -> u64 {
    use MemKind::*;
    match kind {
        I32U8 | I64U8 => bits & 0xff,
        I32U16 | I64U16 => bits & 0xffff,
        I64U32 => bits & 0xffff_ffff,
        I32S8 => bits as u8 as i8 as i32 as u32 as u64,
        I64S8 => bits as u8 as i8 as i64 as u64,
        I32S16 => bits as u16 as i16 as i32 as u32 as u64,
        I64S16 => bits as u16 as i16 as i64 as u64,
        I64S32 => bits as u32 as i32 as i64 as u64,
        I32 | I64 | F32 | F64 | V128 => bits,
    }
}

/// Whether reloading what `Store { kind, value }` wrote yields `value` itself.
fn store_forwards(func: &Function, kind: MemKind, value: Value) -> bool {
    if func.value_type(value) != kind.ty() {
        return false;
    }
    if matches!(
        kind,
        MemKind::I32 | MemKind::I64 | MemKind::F32 | MemKind::F64 | MemKind::V128
    ) {
        return true;
    }
    if let Some(bits) = const_of(func, value) {
        return through_memory(kind, bits) == bits;
    }
    matches!(
        func.values[func.resolve(value).index()].def,
        ValueDef::Result(i, 0) if matches!(func.inst(i), InstData::Load { kind: k, .. } if *k == kind)
    )
}

/// Redundant-load elimination and store-to-load forwarding. Acyclic joins
/// can intersect facts or merge differing values on demand. A store to another address value
/// in the same or an unknown alias class, an overlapping store, or a call writing the fact's
/// class drops the facts it may affect; readonly facts survive everything. Terminators are
/// untouched. A marked store of the current value can also disappear.
/// Only new SSA aliases require another round of value numbering.
fn forward_loads(func: &mut Function, cfg_slot: &mut Option<Cfg>, level: OptLevel) -> bool {
    if !func.insts.iter().enumerate().any(|(i, data)| match data {
        InstData::Load { .. } => true,
        InstData::Store { .. } => func.mem_flags(Inst(i as u32)).is_writeback(),
        _ => false,
    }) {
        return false;
    }
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let local = level == OptLevel::Fast;
    let speed = matches!(level, OptLevel::Balanced | OptLevel::Speed);
    let mut snapshots = Snapshots { limit: if speed { KNOWN_MOST } else { KNOWN_CAP }, spare: None };
    let none: Rc<Vec<Known>> = Rc::default();
    // (Most blocks leave memory alone and end with the facts they start with.)
    let mut ends: Vec<Rc<Vec<Known>>> = if local {
        vec![]
    } else {
        vec![none.clone(); func.blocks.len()]
    };
    let mut changed = false;
    let mut removed: Vec<Inst> = Vec::new();
    let mut join_budget = if speed { KNOWN_MOST } else { 16 };
    // One consumer per distinct successor. A loop header does not
    // consume its inputs here, as the final carried-load pass needs them.
    let mut left = if local { vec![] } else { vec![0u32; func.blocks.len()] };
    // The loop header whose memory each block ends with, if nothing on the one way from there wrote any, and
    // the loads of that: what they read may come with each turn.
    let mut since: Vec<Option<Block>> = if speed { vec![None; func.blocks.len()] } else { vec![] };
    let mut carried: Vec<(Block, Block, Inst, Known)> = Vec::new();
    for &b in &cfg.rpo {
        let preds = &cfg.preds[b.index()];
        let mut merge = false;
        // Predecessors are in RPO. Only the last one needs checking.
        let back = !local && preds.last().is_some_and(|p| cfg.rpo_index[p.index()] >= cfg.rpo_index[b.index()]);
        let mut known = match preds {
            [p] if !local && !back => {
                left[p.index()] -= 1;
                if left[p.index()] == 0 {
                    std::mem::replace(&mut ends[p.index()], none.clone())
                } else {
                    ends[p.index()].clone()
                }
            }
            [p, rest @ ..] if !local && !back => {
                merge = speed && preds.len() <= memory::WAYS;
                let mut common = ends[p.index()].clone();
                for other in rest.iter().map(|q| &ends[q.index()]) {
                    if common.is_empty() {
                        break;
                    }
                    if !Rc::ptr_eq(&common, other) {
                        // Sibling snapshots usually share a long prefix.
                        // A fact may also occur elsewhere after a store.
                        let mut same_slot = other.iter();
                        snapshots.retain(&mut common, |e| same_slot.next() == Some(e) || other.contains(e));
                    }
                }
                common
            }
            _ => none.clone(),
        };
        let mut head = match preds {
            _ if !speed => None,
            _ if back => Some(b),
            [p] => since[p.index()],
            _ => None,
        };
        removed.clear();
        for k in 0..func.blocks[b.index()].insts.len() {
            let inst = func.blocks[b.index()].insts[k];
            if head.is_some() && !matches!(func.inst(inst), InstData::Load { .. } | InstData::Prefetch { .. } | InstData::TrapIf { .. })
                && !func.inst(inst).is_pure() && !func.inst(inst).is_terminator()
            {
                head = None;
            }
            match *func.inst(inst) {
                InstData::Load { kind, addr, offset } => {
                    let result = func.results(inst)[0];
                    let flags = func.mem_flags(inst);
                    let (addr, offset) = memory::address(func, addr, offset, func.cell(flags.class));
                    let hit = known
                        .iter()
                        .find(|e| e.addr == addr && e.offset == offset && e.kind == kind);
                    if let Some(e) = hit {
                        let value = func.resolve(e.value);
                        func.replace_uses(result, value);
                        removed.push(inst);
                        changed = true;
                    } else {
                        // (Behind its first byte only where it is a constant.)
                        let within = |e: &&Known| {
                            let past = offset.wrapping_sub(e.offset);
                            e.addr == addr && memory::WIDE.contains(&e.kind)
                                && (past == 0 || past > 0 && past + i64::from(kind.bytes()) <= i64::from(e.kind.bytes()) && const_of(func, e.value).is_some())
                        };
                        let wide = known.iter().find(within).map(|e| (e.kind, e.value, offset.wrapping_sub(e.offset) as u32));
                        if let Some(v) = wide.and_then(|(held, value, past)| memory::narrowed(func, inst, kind, (held, value), past)) {
                            if v != result {
                                func.replace_uses(result, v);
                                removed.push(inst);
                            }
                            changed = true;
                            continue;
                        }
                        let mut fact = Known {
                            addr,
                            offset,
                            kind,
                            value: result,
                            class: flags.class,
                            readonly: flags.readonly,
                        };
                        if merge && join_budget > 0 {
                            if let Some(v) = memory::join_value(func, &ends, preds, b, inst, &fact) {
                                fact.value = v;
                                func.replace_uses(result, v);
                                removed.push(inst);
                                changed = true;
                                join_budget -= 1;
                            }
                        }
                        if let Some(h) = head.filter(|_| removed.last() != Some(&inst)) {
                            carried.push((h, b, inst, fact));
                        }
                        snapshots.push(&mut known, fact);
                    }
                }
                InstData::Store {
                    kind,
                    addr,
                    value,
                    offset,
                } => {
                    merge = false;
                    let flags = func.mem_flags(inst);
                    let class = flags.class;
                    let cell = func.cell(class);
                    let (addr, offset) = memory::address(func, addr, offset, cell);
                    let value = func.resolve(value);
                    let mut unchanged = false;
                    snapshots.retain(&mut known, |e| {
                        // Compare SSA identities, never floating equality (signed
                        // zero and NaN payloads matter). Keep the original fact
                        // without extending it past any possible clobber.
                        if flags.is_writeback()
                            && e.addr == addr
                            && e.offset == offset
                            && e.class == class
                            && e.kind == kind
                            && !e.readonly
                            && func.resolve(e.value) == value
                        {
                            unchanged = true;
                            return true;
                        }
                        e.readonly || memory::spares(func, &flags, (addr, offset, kind), (e.addr, e.offset, e.kind, e.class))
                    });
                    if unchanged {
                        removed.push(inst);
                        continue;
                    }
                    if store_forwards(func, kind, value) {
                        snapshots.push(&mut known, Known {
                            addr,
                            offset,
                            kind,
                            value,
                            class,
                            readonly: false,
                        });
                    }
                }
                InstData::Prefetch { .. } | InstData::TrapIf { .. } => {}
                InstData::Call { .. } | InstData::CallIndirect { .. } => {
                    merge = false;
                    let writes = func.writes(inst);
                    snapshots.retain(&mut known, |e| e.readonly || !writes.may_touch(e.class));
                }
                ref d if d.is_pure() || d.is_terminator() => {}
                _ => {
                    merge = false;
                    known = none.clone();
                }
            }
        }
        remove_in_order(&mut func.blocks[b.index()].insts, &removed);
        if speed {
            since[b.index()] = head;
        }
        // A merge may use every incoming snapshot up to its last load.
        if !local && !back && preds.len() > 1 {
            for &p in preds {
                left[p.index()] -= 1;
                if left[p.index()] == 0 {
                    snapshots.recycle(std::mem::replace(&mut ends[p.index()], none.clone()));
                }
            }
        }
        if !local && !cfg.succs[b.index()].is_empty() {
            left[b.index()] = cfg.succs[b.index()].len() as u32;
            ends[b.index()] = known;
        } else {
            snapshots.recycle(known);
        }
    }
    for (h, b, inst, mut fact) in carried {
        fact.addr = func.resolve(fact.addr);
        let preds = &cfg.preds[h.index()];
        let has = |p: &Block| ends[p.index()].iter().any(|e| func.resolve(e.addr) == fact.addr && e.offset == fact.offset && e.kind == fact.kind);
        if preds.len() > memory::WAYS || !preds.iter().all(has) {
            continue;
        }
        if let Some(v) = memory::join_value(func, &ends, preds, h, inst, &fact) {
            func.replace_uses(func.results(inst)[0], v);
            func.blocks[b.index()].insts.retain(|&i| i != inst);
            changed = true;
        }
    }
    func.resolve_aliases();
    *cfg_slot = Some(cfg);
    changed
}

#[inline]
pub(crate) fn const_of(func: &Function, v: Value) -> Option<u64> {
    match *func.def_of(v)? {
        InstData::Iconst { ty, imm } => Some(eval::iconst(ty, imm)),
        InstData::F32const { bits } => Some(bits as u64),
        InstData::F64const { bits } => Some(bits),
        _ => None,
    }
}

fn const_data(ty: Type, bits: u64) -> InstData {
    match ty {
        Type::I32 => InstData::Iconst {
            ty,
            imm: bits as u32 as i32 as i64,
        },
        Type::I64 => InstData::Iconst {
            ty,
            imm: bits as i64,
        },
        Type::F32 => InstData::F32const { bits: bits as u32 },
        Type::F64 => InstData::F64const { bits },
        Type::V128 => unreachable!("vector constants are not scalar-folded"),
    }
}

/// One-step absorption of a mask, even at low compilation budgets.
/// Full inter-block known-bit reasoning lives in the ranges pass.
fn redundant_mask(f: &Function, op: BinaryOp, value: Value, mask: Value) -> bool {
    let ValueDef::Result(i, 0) = f.values[f.resolve(value).index()].def else {
        return false;
    };
    match *f.inst(i) {
        InstData::Binary { op: inner, args } if op == inner => {
            if args.contains(&mask) {
                return true;
            }
            let Some(outer) = const_of(f, mask) else {
                return false;
            };
            args.iter().any(|&v| {
                const_of(f, v).is_some_and(|bits| {
                    if op == BinaryOp::Band {
                        bits & !outer == 0
                    } else {
                        outer & !bits == 0
                    }
                })
            })
        }
        InstData::Load { kind, .. }
            if op == BinaryOp::Band && !kind.is_signed() && kind.bytes() < 8 =>
        {
            let max = (1u64 << (kind.bytes() * 8)) - 1;
            const_of(f, mask).is_some_and(|m| max & !m == 0)
        }
        _ => false,
    }
}

/// The number `data` gives the negation of.
fn negated(func: &Function, data: &InstData) -> Option<Value> {
    match *data {
        InstData::Unary { op: UnaryOp::Fneg, arg } => Some(arg),
        InstData::Binary { op: BinaryOp::Fsub, args: [zero, x] } => {
            let minus = if func.value_type(x) == Type::F64 { (-0.0f64).to_bits() } else { u64::from((-0.0f32).to_bits()) };
            (const_of(func, zero) == Some(minus)).then_some(x)
        }
        _ => None,
    }
}

/// Whether `v` is 0 or 1 by what makes it.
pub(crate) fn is_truth(func: &Function, v: Value, depth: usize) -> bool {
    let ValueDef::Result(i, n) = func.values[func.resolve(v).index()].def else { return false };
    match *func.inst(i) {
        InstData::IntCmp { .. } | InstData::FloatCmp { .. } => n == 0,
        InstData::CheckedBinary { .. } => n == 1,
        InstData::Iconst { imm, .. } => imm == 0 || imm == 1,
        InstData::Binary { op: BinaryOp::Band | BinaryOp::Bor | BinaryOp::Bxor, args: [a, b] } => {
            depth > 0 && is_truth(func, a, depth - 1) && is_truth(func, b, depth - 1)
        }
        _ => false,
    }
}

/// The condition that `data` chooses 1 or 0 by, which is that itself.
fn truth_of(func: &Function, data: &InstData) -> Option<Value> {
    let InstData::Select { cond, if_true, if_false } = *data else { return None };
    let one = func.value_type(if_true) == Type::I32 && const_of(func, if_true) == Some(1) && const_of(func, if_false) == Some(0);
    (one && is_truth(func, cond, 4)).then_some(cond)
}

/// A test of a 0 or 1: the value tested, and whether the test says the same as it.
fn tested_truth(func: &Function, data: &InstData) -> Option<(Value, bool)> {
    let InstData::IntCmp { cc: cc @ (IntCC::Eq | IntCC::Ne), args: [a, b] } = *data else { return None };
    let (x, c) = match (const_of(func, a), const_of(func, b)) {
        (None, Some(c @ (0 | 1))) => (narrow(func, a), c),
        (Some(c @ (0 | 1)), None) => (narrow(func, b), c),
        _ => return None,
    };
    is_truth(func, x, 4).then_some((x, (cc == IntCC::Eq) == (c == 1)))
}

/// The I32 that `v` is with zeros above it, or `v` itself.
fn narrow(func: &Function, v: Value) -> Value {
    let ValueDef::Result(i, 0) = func.values[func.resolve(v).index()].def else { return v };
    match *func.inst(i) {
        InstData::Convert { op: ConvOp::Uext, arg, .. } => func.resolve(arg),
        _ => v,
    }
}

/// What the word `w` was made of by setting bits, when `mask` leaves just what it had: the lower bits next to
/// the highest tag ([`Function::top`]), or a 0 or 1.
fn unpacked(func: &Function, w: Value, mask: Value) -> Option<Value> {
    let mask = const_of(func, mask)?;
    let ValueDef::Result(i, 0) = func.values[func.resolve(w).index()].def else { return None };
    let InstData::Binary { op: BinaryOp::Bor, args: [x, y] } = *func.inst(i) else { return None };
    let (x, set) = match (const_of(func, x), const_of(func, y)) {
        (_, Some(set)) => (func.resolve(x), set),
        (Some(set), _) => (func.resolve(y), set),
        _ => return None,
    };
    let lower = func.top.is_some_and(|(by, top)| mask == (1 << by) - 1 && set == top << by);
    (lower || mask & 1 != 0 && set & mask == 0 && is_truth(func, narrow(func, x), 4)).then_some(x)
}

/// The bits of 1 as a float of type `ty`.
fn float_one(ty: Type) -> u64 {
    if ty == Type::F64 { 1f64.to_bits() } else { 1f32.to_bits().into() }
}

/// An identity that makes `inst` equal to one of its operands.
fn identity(func: &Function, data: &InstData, tested: Option<(Value, bool)>) -> Option<Value> {
    use BinaryOp::*;
    if let Some(x) = negated(func, data) {
        let ValueDef::Result(i, 0) = func.values[func.resolve(x).index()].def else { return None };
        return negated(func, func.inst(i));
    }
    if let Some((x, true)) = tested {
        return (func.value_type(x) == Type::I32).then_some(x);
    }
    if let Some(cond) = truth_of(func, data) {
        return Some(cond);
    }
    match data {
        InstData::Binary { op, args: [a, b] } => {
            let (ca, cb) = (const_of(func, *a), const_of(func, *b));
            let ty = func.value_type(*a);
            let ones = eval::norm(ty, u64::MAX);
            match op {
                Iadd | Bor | Bxor if cb == Some(0) => Some(*a),
                Iadd | Bor | Bxor if ca == Some(0) => Some(*b),
                Isub | Ishl | Ushr | Sshr | Rotl | Rotr if cb == Some(0) => Some(*a),
                Isub => match func.values[func.resolve(*b).index()].def {
                    ValueDef::Result(i, 0) => match *func.inst(i) {
                        InstData::Binary { op: Isub, args: [x, y] } if func.resolve(x) == func.resolve(*a) => Some(func.resolve(y)),
                        _ => None,
                    },
                    _ => None,
                },
                Imul | UmulHigh | Band if cb == Some(0) => Some(*b),
                Imul | UmulHigh | Band if ca == Some(0) => Some(*a),
                Bor if cb == Some(ones) => Some(*b),
                Bor if ca == Some(ones) => Some(*a),
                Imul if cb == Some(1) => Some(*a),
                Imul if ca == Some(1) => Some(*b),
                Sdiv | Udiv if cb == Some(1) => Some(*a),
                // All but the bits of a NaN are the operand's.
                Fmul | Fdiv if func.any_nan && cb == Some(float_one(ty)) => Some(*a),
                Fmul if func.any_nan && ca == Some(float_one(ty)) => Some(*b),
                Fsub if func.any_nan && cb == Some(0) => Some(*a),
                // The sum with zero is another value for a negative zero alone.
                Fadd if cb == Some(0) && from_integer(func, *a) => Some(*a),
                Fadd if ca == Some(0) && from_integer(func, *b) => Some(*b),
                Band if cb == Some(ones) => Some(*a),
                Band if ca == Some(ones) => Some(*b),
                Band if (ca.is_some() || cb.is_some()) && unpacked(func, *a, *b).or_else(|| unpacked(func, *b, *a)).is_some() =>
                    unpacked(func, *a, *b).or_else(|| unpacked(func, *b, *a)),
                Band | Bor if a == b || redundant_mask(func, *op, *a, *b) => Some(*a),
                Band | Bor if redundant_mask(func, *op, *b, *a) => Some(*b),
                _ => None,
            }
        }
        InstData::Select {
            cond,
            if_true,
            if_false,
        } => {
            if if_true == if_false {
                return Some(*if_true);
            }
            if cond == if_true && const_of(func, *if_false) == Some(0) {
                return Some(*cond);
            }
            const_of(func, *cond).map(|c| if c as u32 != 0 { *if_true } else { *if_false })
        }
        // The bits of a value, taken back.
        InstData::Convert { op: ConvOp::Bitcast, to, arg } => {
            let ValueDef::Result(i, 0) = func.values[func.resolve(*arg).index()].def else { return None };
            match *func.inst(i) {
                InstData::Convert { op: ConvOp::Bitcast, arg, .. } if func.value_type(arg) == *to => Some(arg),
                _ => None,
            }
        }
        InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg } => {
            let x = narrow(func, *arg);
            (func.value_type(x) == Type::I32).then_some(x)
        }
        _ => None,
    }
}

fn from_integer(func: &Function, v: Value) -> bool {
    matches!(func.def_of(v), Some(InstData::Convert { op: ConvOp::FromSint | ConvOp::FromUint, .. }))
}

/// Reuse new immediates across blocks and insert them in one batch. Inserting
/// ahead of each use separately is quadratic for large straight-line functions.
#[derive(Default)]
struct Constants {
    pooled: FastMap<(Type, u64), Value>,
    insts: Vec<Inst>,
}

impl Constants {
    fn get(&mut self, f: &mut Function, ty: Type, bits: u64) -> Value {
        *self.pooled.entry((ty, bits)).or_insert_with(|| {
            let inst = f.make_inst(const_data(ty, bits));
            self.insts.push(inst);
            f.results(inst)[0]
        })
    }

    fn insert(self, f: &mut Function) {
        if !self.insts.is_empty() {
            let entry = f.entry();
            f.blocks[entry.index()].insts.splice(..0, self.insts);
        }
    }
}

/// An unsigned comparison of a constant with a value whose upper bound decides it.
fn bounded_cmp(f: &Function, cc: IntCC, a: Value, b: Value) -> Option<u64> {
    let (cc, x, c) = match (const_of(f, a), const_of(f, b)) {
        (None, Some(c)) => (cc, a, c),
        (Some(c), None) => (cc.swap(), b, c),
        _ => return None,
    };
    let hi = float_field_bound(f, x)?;
    match cc {
        IntCC::Ule if hi <= c => Some(1),
        IntCC::Ult if hi < c => Some(1),
        IntCC::Ugt if hi <= c => Some(0),
        IntCC::Uge if hi < c => Some(0),
        _ => None,
    }
}

/// The largest value of `(bits(n) >> k) & m` for a double `n` converted from an integer, when
/// the mask leaves out the sign: the exponent of such a double is at most that of 2^64, so it is
/// never an infinity or a NaN (a NaN-boxing check of its bits always finds a number).
fn float_field_bound(f: &Function, v: Value) -> Option<u64> {
    let InstData::Binary { op: BinaryOp::Band, args: [x, m] } = *f.def_of(v)? else { return None };
    let (x, m) = match (const_of(f, m), const_of(f, x)) {
        (Some(m), _) => (x, m),
        (None, Some(k)) => (m, k),
        _ => return None,
    };
    let InstData::Binary { op: BinaryOp::Ushr, args: [y, k] } = *f.def_of(x)? else { return None };
    let k = const_of(f, k)?;
    if !(1..64).contains(&k) || m >= 1u64 << (63 - k) {
        return None;
    }
    let InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg: n } = *f.def_of(y)? else { return None };
    if f.value_type(n) != Type::F64 || !f.is_int_to_float(n) {
        return None;
    }
    // Biased exponent of 2^64 (an unsigned conversion may round up to it).
    const MAX_EXP: u64 = 1023 + 64;
    Some(m.min((((MAX_EXP + 1) << 52) - 1) >> k))
}

/// A comparison of a constant with a choice between two: the condition of the choice, and the
/// result when both compare alike, else how the condition compares with zero.
fn chosen_compare(f: &Function, data: &InstData) -> Option<(Value, Result<u64, IntCC>)> {
    let (InstData::IntCmp { args: [a, b], .. } | InstData::FloatCmp { args: [a, b], .. }) = *data else { return None };
    let (pick, other) = match (const_of(f, a), const_of(f, b)) {
        (None, Some(_)) => (a, b),
        (Some(_), None) => (b, a),
        _ => return None,
    };
    let ValueDef::Result(i, 0) = f.values[f.resolve(pick).index()].def else { return None };
    let InstData::Select { cond, if_true, if_false } = *f.inst(i) else { return None };
    let (x, y, c) = (const_of(f, if_true)?, const_of(f, if_false)?, const_of(f, other)?);
    let with = |n: u64| eval::pure_inst(f, data, |v| if v == pick { n } else { c });
    let (x, y) = (with(x)?, with(y)?);
    if f.value_type(cond) != Type::I32 {
        return None;
    }
    Some((cond, if x == y { Ok(x) } else { Err(if x != 0 { IntCC::Ne } else { IntCC::Eq }) }))
}

/// The comparison of a whole word that says the same as `a cc b`, one of its upper bits alone with the most
/// they are ([`Function::top`]).
fn compared_top(f: &Function, cc: IntCC, a: Value, b: Value) -> Option<(IntCC, Value, u64)> {
    let ((by, top), to) = (f.top?, const_of(f, b)?);
    let cc = match cc {
        IntCC::Eq => IntCC::Uge,
        IntCC::Ne => IntCC::Ult,
        _ => return None,
    };
    let ValueDef::Result(i, 0) = f.values[f.resolve(a).index()].def else { return None };
    let InstData::Binary { op, args: [word, n] } = *f.inst(i) else { return None };
    let n = const_of(f, n)?;
    let upper = match op {
        BinaryOp::Ushr => to == top && n == u64::from(by),
        BinaryOp::Band => to == top << by && n == u64::MAX << by,
        _ => false,
    };
    upper.then_some((cc, f.resolve(word), top << by))
}

/// Exact integer strength reductions. Keep signed division/remainder for the
/// target unless the sign is proved: rounding towards zero differs from shift.
fn reduce(f: &mut Function, i: Inst, constants: &mut Constants, tested: Option<(Value, bool)>) {
    use BinaryOp::*;
    if let Some((cond, either)) = chosen_compare(f, f.inst(i)) {
        f.insts[i.index()] = match either {
            Ok(r) => const_data(Type::I32, r),
            Err(cc) => InstData::IntCmp { cc, args: [cond, constants.get(f, Type::I32, 0)] },
        };
        return;
    }
    if let Some((x, false)) = tested {
        if let ValueDef::Result(of, 0) = f.values[f.resolve(x).index()].def {
            match *f.inst(of) {
                InstData::IntCmp { cc, args } => {
                    f.insts[i.index()] = InstData::IntCmp { cc: cc.inverse(), args };
                    return;
                }
                InstData::FloatCmp { cc: cc @ (FloatCC::Eq | FloatCC::Ne), args } => {
                    let cc = if cc == FloatCC::Eq { FloatCC::Ne } else { FloatCC::Eq };
                    f.insts[i.index()] = InstData::FloatCmp { cc, args };
                    return;
                }
                _ => {}
            }
        }
    }
    let (op, x, k) = match *f.inst(i) {
        InstData::IntCmp { cc, args: [a, b] } if a == b => {
            f.insts[i.index()] = const_data(Type::I32, eval::icmp(cc, f.value_type(a), 0, 0));
            return;
        }
        InstData::IntCmp { cc, args: [a, b] } => {
            if let Some((cc, word, least)) = compared_top(f, cc, a, b) {
                f.insts[i.index()] = InstData::IntCmp { cc, args: [word, constants.get(f, Type::I64, least)] };
                return;
            }
            if let Some(r) = bounded_cmp(f, cc, a, b) {
                f.insts[i.index()] = const_data(Type::I32, r);
            }
            return;
        }
        InstData::Binary {
            op: Isub | Bxor,
            args: [a, b],
        } if a == b => {
            f.insts[i.index()] = const_data(f.value_type(a), 0);
            return;
        }
        InstData::Binary { op: Fdiv, args: [a, b] } => {
            // The reciprocal of a power of two is exact, and so is every product with it that the
            // quotient is.
            let ty = f.value_type(a);
            let (low, bias) = if ty == Type::F64 { (52, 1023) } else { (23, 127) };
            let Some(k) = const_of(f, b).filter(|k| k & ((1 << low) - 1) == 0) else { return };
            let sign = 1u64 << (ty.bits() - 1);
            let e = (k & !sign) >> low;
            if (1..2 * bias).contains(&e) {
                let rhs = constants.get(f, ty, k & sign | (2 * bias - e) << low);
                f.insts[i.index()] = InstData::Binary { op: Fmul, args: [a, rhs] };
            }
            return;
        }
        InstData::Binary {
            op: op @ (Imul | Udiv | Urem),
            args: [a, b],
        } => {
            if let Some(k) = const_of(f, b) {
                (op, a, k)
            } else if op == Imul {
                let Some(k) = const_of(f, a) else { return };
                (op, b, k)
            } else {
                return;
            }
        }
        _ => return,
    };
    if !k.is_power_of_two() {
        return;
    }
    let ty = f.value_type(x);
    let (op, bits) = match op {
        Urem if k == 1 => {
            f.insts[i.index()] = const_data(ty, 0);
            return;
        }
        Urem => (Band, k - 1),
        Udiv => (Ushr, k.trailing_zeros() as u64),
        Imul => (Ishl, k.trailing_zeros() as u64),
        _ => unreachable!(),
    };
    let rhs = constants.get(f, ty, bits);
    f.insts[i.index()] = InstData::Binary { op, args: [x, rhs] };
}

/// Dominator-scoped global value numbering with folding.
pub fn gvn(func: &mut Function) {
    gvn_cached(func, &mut None);
}

/// What tells one computation from another: the operation in the first word, operands in the second.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key(u64, u64);

struct Numbered {
    key: Key,
    value: Value,
    /// Where `Numbers::heads` has its hash, and what was there before it.
    head: u32,
    next: u32,
}

/// The values that computations gave in the blocks around the current one.
struct Numbers {
    /// By hash: 1 + the number of the last entry with it, 0 for none.
    heads: Vec<u32>,
    entries: Vec<Numbered>,
    /// The vector constants there are, which a key has by number.
    wide: Vec<(u64, u64)>,
}

impl Numbers {
    /// For a function of `insts` instructions.
    fn new(insts: usize) -> Numbers {
        Numbers { heads: vec![0; (insts / 2).clamp(32, 1 << 14).next_power_of_two()], entries: Vec::new(), wide: Vec::new() }
    }

    /// Ordering by SSA id suffices for the key. It never changes the
    /// instruction, so there is no need to look up which operand is constant.
    fn key(&mut self, data: &InstData) -> Option<Key> {
        let of = |tag: u64, op: u64, x: u64| Key(tag | op << 8, x);
        let pair = |[a, b]: [Value; 2]| u64::from(a.0) | u64::from(b.0) << 32;
        Some(match *data {
            InstData::Iconst { ty, imm } => of(0, ty as u64, imm as u64),
            InstData::F32const { bits } => of(1, 0, bits.into()),
            InstData::F64const { bits } => of(2, 0, bits),
            InstData::Binary { op, args: [a, b] } if op.is_commutative() && a > b => of(3, op as u64, pair([b, a])),
            InstData::Binary { op, args } => of(3, op as u64, pair(args)),
            InstData::IntCmp { cc, args: [a, b] } if a > b => of(4, cc.swap() as u64, pair([b, a])),
            InstData::IntCmp { cc, args } => of(4, cc as u64, pair(args)),
            InstData::FloatCmp { cc, args } => of(5, cc as u64, pair(args)),
            InstData::Unary { op, arg } => of(6, op as u64, arg.0.into()),
            InstData::Convert { op, to, arg } => of(7, op as u64 | (to as u64) << 8, arg.0.into()),
            InstData::Select { cond, if_true, if_false } => of(8, u64::from(cond.0) << 24, pair([if_true, if_false])),
            InstData::Load { kind, addr, offset } => of(9, kind as u64 | u64::from(offset as u32) << 24, addr.0.into()),
            InstData::Vzero => of(10, 0, 0),
            InstData::VectorBinary { op, args } => of(11, op as u64, pair(args)),
            InstData::Vsplat { lane, arg } => of(12, lane as u64, arg.0.into()),
            InstData::Vextract { lane, idx, arg } => of(13, lane as u64 | u64::from(idx) << 8, arg.0.into()),
            InstData::Vconst { lo, hi } => {
                let n = self.wide.iter().position(|w| *w == (lo, hi)).unwrap_or_else(|| {
                    self.wide.push((lo, hi));
                    self.wide.len() - 1
                });
                of(14, 0, n as u64)
            }
            _ => return None,
        })
    }

    /// The value that `key` has already; else it has `value` from now on.
    fn number(&mut self, key: Key, value: Value) -> Option<Value> {
        let mixed = (key.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ key.1).wrapping_mul(0xff51_afd7_ed55_8ccd);
        let head = (mixed >> 40) as usize & (self.heads.len() - 1);
        let mut at = self.heads[head];
        while let Some(k) = at.checked_sub(1) {
            let entry = &self.entries[k as usize];
            if entry.key == key {
                return Some(entry.value);
            }
            at = entry.next;
        }
        self.entries.push(Numbered { key, value, head: head as u32, next: self.heads[head] });
        self.heads[head] = self.entries.len() as u32;
        None
    }

    /// Forget all but the first `mark` entries.
    fn undo(&mut self, mark: usize) {
        for entry in self.entries.drain(mark..).rev() {
            self.heads[entry.head as usize] = entry.next;
        }
    }
}

/// Turn a branch with a known destination into a jump. Dominator facts
/// are optional so the temporary tier only needs the terminator itself.
#[inline]
fn fold_branch(func: &mut Function, inst: Inst, facts: &[Option<bool>], sets: Option<&sets::Sets>) -> bool {
    let dest = match func.inst(inst) {
        InstData::Brif { cond, then, else_, .. } => {
            if let Some(c) = const_of(func, *cond) {
                if c as u32 != 0 { then } else { else_ }
            } else if let Some(&Some(t)) = facts.get(func.resolve(*cond).index()) {
                if t { then } else { else_ }
            } else if sets.is_some_and(|s| s.any_holds(func, *cond)) || then == else_ {
                then
            } else {
                return false;
            }
        }
        InstData::BrTable { index, targets, default } => {
            let Some(c) = const_of(func, *index).or_else(|| sets?.single(func, *index)) else { return false };
            targets.get(c as u32 as usize).unwrap_or(default)
        }
        _ => return false,
    };
    func.insts[inst.index()] = InstData::Jump { dest: dest.clone() };
    true
}

/// [`gvn`] over `cfg` when present (it must describe `func`); afterwards `cfg` is `None` if
/// the pass changed a terminator, and otherwise still describes `func`.
fn gvn_cached(func: &mut Function, cfg_slot: &mut Option<Cfg>) {
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    use crate::cfg::DomVisit;
    let mut constants = Constants::default();
    let mut numbers = Numbers::new(func.insts.len());
    // SSA ids are dense. Allocate one byte per value only on the first
    // useful assumption, and roll it back with the expression table.
    let mut facts: Vec<Option<bool>> = Vec::new();
    let mut fact_log: Vec<Value> = Vec::new();
    let mut sets = sets::Sets::default();
    let mut terminators_changed = false;
    let mut walk = cfg.dom_walk::<(usize, usize, usize)>();
    let mut removed: Vec<Inst> = Vec::new();
    while let Some(step) = walk.next() {
        let b = match step {
            DomVisit::Leave((mark, fact_mark, set_mark)) => {
                sets.undo(set_mark);
                numbers.undo(mark);
                for v in fact_log.drain(fact_mark..) {
                    facts[v.index()] = None;
                }
                continue;
            }
            DomVisit::Enter(b) => b,
        };
        let mark = numbers.entries.len();
        let fact_mark = fact_log.len();
        let set_mark = sets.mark();
        if let Some((cond, taken)) = incoming_condition(func, &cfg, b) {
            assume(func, &mut facts, &mut fact_log, &mut sets, cond, taken);
        }
        removed.clear();
        let mut at = 0;
        while at < func.blocks[b.index()].insts.len() {
            let inst = func.blocks[b.index()].insts[at];
            at += 1;
            // Only rewrite operands here if this pass can use them. The
            // final resolve_aliases also covers calls, stores and returns.
            match func.inst(inst) {
                InstData::Jump { .. } => {
                    if !fact_log.is_empty() {
                        carry_facts(func, inst, &facts, &mut constants);
                    }
                    continue;
                }
                data @ (InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. }) => {
                    let result = func.results(inst)[0];
                    if let Some(v) = numbers.key(data).and_then(|key| numbers.number(key, result)) {
                        func.replace_uses(result, v);
                        removed.push(inst);
                    }
                    continue;
                }
                InstData::Load { .. } if !func.mem_flags(inst).readonly => continue,
                InstData::Store { .. } | InstData::Call { .. } | InstData::CallIndirect { .. }
                | InstData::Return { .. } | InstData::Prefetch { .. } | InstData::CheckedBinary { .. } => continue,
                _ => {}
            }
            if func.has_pending_aliases() {
                let values = &func.values;
                let mut stale = false;
                func.inst(inst).for_each_arg(|a| stale |= matches!(values[a.index()].def, ValueDef::Alias(_)));
                if stale {
                    func.insts[inst.index()].map_args(|mut v| {
                        while let ValueDef::Alias(to) = values[v.index()].def {
                            v = to;
                        }
                        v
                    });
                }
            }
            if matches!(func.inst(inst), InstData::Brif { .. }) {
                carry_facts(func, inst, &facts, &mut constants);
            }
            // Recover an exact integer without an FP conversion when bit
            // operations or array indexing consume an unboxed local.
            if let InstData::Convert {
                op: op @ (ConvOp::ToInt32Modulo | ConvOp::ToSintSat | ConvOp::ToSintAny | ConvOp::ToSintWhole | ConvOp::ToSint),
                to,
                arg,
            } = func.inst(inst)
            {
                // One that does not fit gives any number.
                if let (ConvOp::ToSintAny | ConvOp::ToSintWhole, Type::I32, Some(whole)) = (*op, *to, func.i64_source(*arg)) {
                    func.insts[inst.index()] = InstData::Convert { op: ConvOp::Wrap, to: Type::I32, arg: whole };
                } else if let Some(integer) = func.i32_roundtrip(*arg, *op) {
                    if *to == Type::I32 {
                        let result = func.results(inst)[0];
                        func.replace_uses(result, integer);
                        removed.push(inst);
                        continue;
                    }
                    if *to == Type::I64 {
                        func.insts[inst.index()] = InstData::Convert {
                            op: ConvOp::Sext,
                            to: Type::I64,
                            arg: integer,
                        };
                    }
                }
            }

            // An I32 widened to I64 converts to the same float as the I32 itself.
            if let InstData::Convert {
                op: ConvOp::FromSint,
                to,
                arg,
            } = *func.inst(inst)
            {
                if let ValueDef::Result(source, 0) = func.values[arg.index()].def {
                    if let InstData::Convert {
                        op: ConvOp::Sext,
                        arg: narrow,
                        ..
                    } = *func.inst(source)
                    {
                        if func.value_type(narrow) == Type::I32 {
                            func.insts[inst.index()] = InstData::Convert {
                                op: ConvOp::FromSint,
                                to,
                                arg: narrow,
                            };
                        }
                    }
                }
            }

            // Branch folding.
            match func.inst(inst) {
                InstData::Brif { .. } | InstData::BrTable { .. } => {
                    terminators_changed |= fold_branch(func, inst, &facts, Some(&sets));
                    continue;
                }
                InstData::TrapIf { cond, code } => {
                    match const_of(func, *cond)
                        .map(|c| c != 0)
                        .or_else(|| facts.get(cond.index()).copied().flatten())
                    {
                        Some(false) => removed.push(inst),
                        Some(true) => {
                            // Always traps: the rest of the block is dead.
                            let code = *code;
                            func.insts[inst.index()] = InstData::Trap { code };
                            func.blocks[b.index()].insts.truncate(at);
                            terminators_changed = true;
                            break;
                        }
                        // Executing the next instruction proves the guard passed.
                        None => assume(func, &mut facts, &mut fact_log, &mut sets, *cond, false),
                    }
                    continue;
                }
                InstData::Select {
                    cond,
                    if_true,
                    if_false,
                } => {
                    if let Some(&Some(truth)) = facts.get(cond.index()) {
                        let value = if truth { *if_true } else { *if_false };
                        func.replace_uses(func.results(inst)[0], value);
                        removed.push(inst);
                        continue;
                    }
                }
                _ => {}
            }

            if !fact_log.is_empty() {
                match flag_of_known(func, &facts, func.inst(inst)) {
                    Some(Ok(v)) => {
                        func.replace_uses(func.results(inst)[0], v);
                        removed.push(inst);
                        continue;
                    }
                    Some(Err(bits)) => func.insts[inst.index()] = const_data(Type::I32, bits),
                    None => {}
                }
            }
            if let Some(bits) = fold_int_float_compare(func, func.inst(inst)) {
                func.insts[inst.index()] = const_data(Type::I32, bits);
            }
            if let Some((cc, lhs, rhs)) = int_compare_of_float_compare(func, func.inst(inst)) {
                let lhs = materialize_i32(func, b, &mut at, lhs);
                let rhs = materialize_i32(func, b, &mut at, rhs);
                func.insts[inst.index()] = InstData::IntCmp {
                    cc,
                    args: [lhs, rhs],
                };
            }
            if let (InstData::IntCmp { cc, args: [a, b] }, Some(&cond)) =
                (func.inst(inst), fact_log.last())
            {
                if let Some(truth) =
                    ranges::adjacent(func, cond, facts[cond.index()].unwrap(), *cc, *a, *b)
                {
                    func.insts[inst.index()] = const_data(Type::I32, truth as u64);
                }
            }
            if func.any_nan {
                take_any_nan(func, inst);
            }
            if let InstData::IntCmp { cc, args } = *func.inst(inst) {
                if let Some(truth) = sets.decide(func, cc, args) {
                    func.insts[inst.index()] = const_data(Type::I32, truth as u64);
                }
            }
            let data = func.inst(inst);
            // A readonly load equals any dominating load of the same location.
            if matches!(data, InstData::Load { .. }) && func.mem_flags(inst).readonly {
                let result = func.results(inst)[0];
                if let Some(v) = numbers.key(data).and_then(|key| numbers.number(key, result)) {
                    func.replace_uses(result, v);
                    removed.push(inst);
                }
                continue;
            }
            if !data.is_pure() && !is_foldable_trapping(data) {
                continue;
            }
            // Multi-result arithmetic must preserve both the value and overflow flag.
            if func.results(inst).len() != 1 {
                continue;
            }
            let result = func.results(inst)[0];
            let ty = func.value_type(result);

            // Constant folding (trapping ops fold only when defined).
            let known = |a: Value| const_of(func, a).or_else(|| sets.single(func, a));
            let mut args_const = true;
            data.for_each_arg(|a| args_const = args_const && known(a).is_some());
            if args_const
                && !matches!(
                    data,
                    InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. }
                )
            {
                if let Some(bits) = eval::pure_inst(func, data, |a| known(a).unwrap()) {
                    func.insts[inst.index()] = const_data(ty, bits);
                }
            } else {
                // Both the identity and its inverse use the same test.
                let tested = tested_truth(func, data);
                if let Some(v) = identity(func, data, tested) {
                    func.replace_uses(result, func.resolve(v));
                    removed.push(inst);
                    continue;
                }
                if !args_const {
                    reduce(func, inst, &mut constants, tested);
                }
            }
            if !func.inst(inst).is_pure() {
                continue;
            }

            if let Some(v) = numbers.key(func.inst(inst)).and_then(|key| numbers.number(key, result)) {
                func.replace_uses(result, v);
                removed.push(inst);
            }
        }
        remove_in_order(&mut func.blocks[b.index()].insts, &removed);
        if mark != numbers.entries.len() || fact_mark != fact_log.len() {
            walk.save((mark, fact_mark, set_mark));
        }
    }
    constants.insert(func);
    func.resolve_aliases();
    if !terminators_changed {
        *cfg_slot = Some(cfg);
    }
}

/// Let arithmetic, comparisons and conversions of floats take the operands that a choice of the usual
/// NaN for any other was made of ([`Function::any_nan`]).
fn take_any_nan(func: &mut Function, inst: Inst) {
    let float = |v: Value| matches!(func.value_type(v), Type::F64 | Type::F32);
    let takes = match *func.inst(inst) {
        InstData::Binary { args: [a, _], .. } | InstData::FloatCmp { args: [a, _], .. } => float(a),
        InstData::Unary { arg, .. } => float(arg),
        InstData::Convert { op, arg, .. } => op != ConvOp::Bitcast && float(arg),
        _ => false,
    };
    if !takes {
        return;
    }
    let mut data = func.inst(inst).clone();
    let mut changed = false;
    data.map_args(|v| {
        let of = chosen_nan(func, v);
        changed |= of.is_some();
        of.unwrap_or(v)
    });
    if changed {
        func.insts[inst.index()] = data;
    }
}

/// The number whose bits `v` has, but for the usual NaN in place of any other.
fn chosen_nan(func: &Function, v: Value) -> Option<Value> {
    let made = |v: Value| match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, 0) => Some(func.inst(i)),
        _ => None,
    };
    let &InstData::Convert { op: ConvOp::Bitcast, to: Type::F64, arg } = made(v)? else { return None };
    usual_nan(func, arg).map(|(n, _)| n)
}

/// The F64 `n` and the bits of a NaN where the I64 `v` is the bits of `n`, or those when `n` is one.
pub(crate) fn usual_nan(func: &Function, v: Value) -> Option<(Value, u64)> {
    let made = |v: Value| match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, 0) => Some(func.inst(i)),
        _ => None,
    };
    let &InstData::Select { cond, if_true, if_false } = made(v)? else { return None };
    let &InstData::Convert { op: ConvOp::Bitcast, arg: n, .. } = made(if_true)? else { return None };
    let &InstData::FloatCmp { cc: FloatCC::Eq, args: [x, y] } = made(cond)? else { return None };
    let n = func.resolve(n);
    let same = func.resolve(x) == n && func.resolve(y) == n;
    let nan = const_of(func, if_false)?;
    (same && func.value_type(n) == Type::F64 && f64::from_bits(nan).is_nan()).then_some((n, nan))
}

/// Pass on what is known of a condition where the branch `inst` passes the condition: nothing then has
/// to have it as a number.
fn carry_facts(func: &mut Function, inst: Inst, facts: &[Option<bool>], constants: &mut Constants) {
    let mut pass = |func: &mut Function, slot: usize, cond: Option<(Value, bool)>| {
        // Materializing a constant can grow the instruction arena. Take
        // just the arguments and put them back by index, keeping the
        // original storage even when the list is too long to fit inline.
        let mut args = std::mem::take(&mut func.insts[inst.index()].successor_mut(slot).args);
        for a in &mut args {
            let v = func.resolve(*a);
            // What a loop only passes on is not to look like something that changes.
            if matches!(func.values[v.index()].def, ValueDef::Param(..)) {
                continue;
            }
            let known = match cond {
                Some((c, truth)) if c == v => Some(truth),
                _ => facts.get(v.index()).copied().flatten(),
            };
            let Some(truth) = known.filter(|&truth| func.value_type(v) == Type::I32 && (!truth || is_truth(func, v, 4))) else { continue };
            if const_of(func, v).is_none() {
                *a = constants.get(func, Type::I32, truth.into());
            }
        }
        func.insts[inst.index()].successor_mut(slot).args = args;
    };
    match func.inst(inst) {
        InstData::Jump { dest } if !dest.args.is_empty() => pass(func, 0, None),
        InstData::Brif { cond, then, else_, .. } => {
            let (yes, no) = (!then.args.is_empty(), !else_.args.is_empty());
            if !yes && !no { return; }
            let cond = func.resolve(*cond);
            if yes { pass(func, 0, Some((cond, true))); }
            if no { pass(func, 1, Some((cond, false))); }
        }
        _ => {}
    }
}

/// Record that `cond` is nonzero (`truth`) or zero for the current dominator scope, and what
/// that implies for the operands of a defining Band (nonzero) or Bor (zero).
/// Two conditions in one, when `facts` have how one of them came out: the other one, or a constant.
fn flag_of_known(func: &Function, facts: &[Option<bool>], data: &InstData) -> Option<Result<Value, u64>> {
    let &InstData::Binary { op: op @ (BinaryOp::Band | BinaryOp::Bor), args: [a, b] } = data else { return None };
    [(a, b), (b, a)].into_iter().find_map(|(x, y)| {
        let holds = facts.get(func.resolve(x).index()).copied().flatten()?;
        match (op, holds) {
            (BinaryOp::Band, false) => Some(Err(0)),
            (BinaryOp::Bor, false) => Some(Ok(y)),
            _ if !is_truth(func, x, 4) || !is_truth(func, y, 4) => None,
            (BinaryOp::Band, _) => Some(Ok(y)),
            _ => Some(Err(1)),
        }
    })
}

fn assume(
    func: &Function,
    facts: &mut Vec<Option<bool>>,
    log: &mut Vec<Value>,
    sets: &mut sets::Sets,
    cond: Value,
    truth: bool,
) {
    let cond = func.resolve(cond);
    if func.value_type(cond) != Type::I32 {
        return;
    }
    each_alike(func, cond, truth, 8, &mut |v| {
        if facts.len() <= v.index() {
            facts.resize(func.values.len(), None);
        }
        let fact = &mut facts[v.index()];
        if fact.is_none() {
            *fact = Some(truth);
            log.push(v);
            sets.assume(func, v, truth);
        }
    });
}

/// Give `f` the conditions that are nonzero (`truth`) or zero because `cond` is, which comes first.
fn each_alike(func: &Function, cond: Value, truth: bool, depth: usize, f: &mut impl FnMut(Value)) {
    let cond = func.resolve(cond);
    f(cond);
    let ValueDef::Result(inst, 0) = func.values[cond.index()].def else { return };
    let &InstData::Binary { op, args } = func.inst(inst) else { return };
    if depth > 0 && op == if truth { BinaryOp::Band } else { BinaryOp::Bor } {
        args.into_iter().for_each(|a| each_alike(func, a, truth, depth - 1, f));
    }
}

fn is_foldable_trapping(data: &InstData) -> bool {
    matches!(data, InstData::Binary { .. } | InstData::Convert { .. })
}

/// Remove overwritten private stores, unused pure instructions, unused
/// loads that cannot trap and unused block parameters.
pub fn dce(func: &mut Function) {
    let removable = |func: &Function, i: Inst| {
        func.inst(i).is_pure()
            || matches!(func.inst(i), InstData::Load { .. })
                && (func.mem_flags(i).notrap || func.mem_flags(i).is_stable())
    };
    let mut live = vec![false; func.values.len()];
    let mut work = Vec::new();
    let mark = |v: Value, live: &mut Vec<bool>, work: &mut Vec<Value>| {
        if !live[v.index()] {
            live[v.index()] = true;
            work.push(v);
        }
    };
    // Branch edges into each block, for propagating parameter liveness.
    let edges = incoming_all(func);
    // Mark effectful instructions on the first walk and their dependencies
    // below. Both results of checked arithmetic share one operand walk.
    let mut keep = vec![false; func.insts.len()];
    for &b in &func.layout {
        let insts = &func.blocks[b.index()].insts;
        for (at, &inst) in insts.iter().enumerate() {
            let d = func.inst(inst);
            if removable(func, inst) {
                continue;
            }
            if let InstData::Store { kind, addr, offset, .. } = *d {
                if func.mem_flags(inst).is_writeback()
                    && memory::overwritten(func, &insts[at + 1..], kind, addr, offset)
                {
                    continue;
                }
            }
            keep[inst.index()] = true;
            // Effects and control flow: operands are live, except branch arguments, which
            // are live only through their parameter.
            match d {
                InstData::Jump { .. } => {}
                InstData::Brif { cond, .. } => mark(*cond, &mut live, &mut work),
                InstData::BrTable { index, .. } => mark(*index, &mut live, &mut work),
                _ => d.for_each_arg(|a| mark(a, &mut live, &mut work)),
            }
        }
    }
    let entry = func.entry();
    for &p in &func.blocks[entry.index()].params {
        mark(p, &mut live, &mut work);
    }
    let mut live_alias = false;
    while let Some(v) = work.pop() {
        match func.values[v.index()].def {
            ValueDef::Result(inst, _) => {
                if !std::mem::replace(&mut keep[inst.index()], true) {
                    func.inst(inst).for_each_arg(|a| mark(a, &mut live, &mut work));
                }
            }
            ValueDef::Param(b, n) => {
                for &(t, slot) in edges.of(b) {
                    let a = func.inst(t).successors()[slot as usize].args[n as usize];
                    mark(a, &mut live, &mut work);
                }
            }
            ValueDef::Alias(to) => {
                live_alias = true;
                mark(to, &mut live, &mut work);
            }
        }
    }
    let mut dead: Vec<bool> = Vec::new();
    for bi in 0..func.layout.len() {
        let b = func.layout[bi];
        if live_alias {
            // A live alias no longer names its old defining instruction.
            // Keep that result too until its users have been rewritten.
            for &i in &func.blocks[b.index()].insts {
                keep[i.index()] |= func.results(i).iter().any(|r| live[r.index()]);
            }
        }
        let block = &mut func.blocks[b.index()];
        block.insts.retain(|i| keep[i.index()]);
        if b == entry || block.params.is_empty() {
            continue;
        }
        dead.clear();
        dead.extend(
            func.blocks[b.index()]
                .params
                .iter()
                .map(|p| !live[p.index()]),
        );
        if dead.iter().any(|&d| d) {
            remove_params(func, b, &dead, edges.of(b));
        }
    }
}

/// Move pure instructions whose results only exits (blocks from which every path ends the
/// function, or marked cold) read into those exits, one copy per exit block that uses them:
/// the hot path stops computing values (a Number materialized for a deoptimization snapshot) it never reads, and
/// they stop occupying registers there.
/// Per-value lists of the blocks reading it, in one allocation (a list that outgrows its slot
/// moves to the end).
struct UseLists {
    ranges: Vec<(u32, u32, u32)>,
    items: Vec<Block>,
}

impl UseLists {
    fn list(&self, v: Value) -> &[Block] {
        let (start, len, _) = self.ranges[v.index()];
        &self.items[start as usize..(start + len) as usize]
    }

    fn push(&mut self, v: Value, b: Block) {
        let (start, len, cap) = self.ranges[v.index()];
        if len == cap {
            let new_cap = (cap * 2).max(4);
            let new_start = self.items.len() as u32;
            self.items
                .extend_from_within(start as usize..(start + len) as usize);
            self.items
                .resize(new_start as usize + new_cap as usize, Block(0));
            self.ranges[v.index()] = (new_start, len, new_cap);
        }
        let (start, len, cap) = self.ranges[v.index()];
        self.items[(start + len) as usize] = b;
        self.ranges[v.index()] = (start, len + 1, cap);
    }

    fn swap_remove_first(&mut self, v: Value, b: Block) {
        let (start, len, cap) = self.ranges[v.index()];
        let list = &mut self.items[start as usize..(start + len) as usize];
        if let Some(p) = list.iter().position(|&x| x == b) {
            list.swap(p, len as usize - 1);
            self.ranges[v.index()] = (start, len - 1, cap);
        }
    }

    fn remove_all(&mut self, v: Value, b: Block) {
        let (start, len, cap) = self.ranges[v.index()];
        let list = &mut self.items[start as usize..(start + len) as usize];
        let mut kept = 0;
        for i in 0..list.len() {
            if list[i] != b {
                list[kept] = list[i];
                kept += 1;
            }
        }
        self.ranges[v.index()] = (start, kept as u32, cap);
    }

    fn grow_to(&mut self, values: usize) {
        self.ranges.resize(values, (0, 0, 0));
    }
}

/// Give the ways from other code into cold blocks, and those out of loops, that pass something only they
/// need a block of their own, for it to be made in.
fn split_ways_out(func: &mut Function, cfg: &Cfg) -> bool {
    let cold = crate::cfg::slow_paths(func, cfg);
    let depth = crate::cfg::loop_depths(func, cfg);
    if !cold.iter().any(|&c| c) && depth.iter().all(|&d| d == 0) {
        return false;
    }
    let out = |b: Block, to: Block| cold[to.index()] || depth[to.index()] < depth[b.index()];
    let free = in_addresses(func, cfg, &cold);
    let mut wanted = vec![false; func.values.len()];
    let mut passed = vec![false; func.values.len()];
    for &b in cfg.rpo.iter().filter(|b| !cold[b.index()]) {
        for &i in &func.blocks[b.index()].insts {
            match func.inst(i) {
                d @ (InstData::Jump { .. } | InstData::Brif { .. }) => {
                    if let InstData::Brif { cond, .. } = d {
                        wanted[cond.index()] = true;
                    }
                    for c in d.successors() {
                        let to = if out(b, c.block) { &mut passed } else { &mut wanted };
                        c.args.iter().for_each(|a| to[a.index()] = true);
                    }
                }
                d => d.for_each_arg(|a| wanted[a.index()] = true),
            }
        }
    }
    let made = depths_made(func, cfg, &depth);
    let moves = |func: &Function, v: Value, rare: bool| {
        passed[v.index()]
            && (!wanted[v.index()] || rare && free[v.index()])
            && const_of(func, v).is_none()
            && matches!(func.values[v.index()].def, ValueDef::Result(i, 0) if func.inst(i).is_pure() && func.results(i).len() == 1 && (rare || takes_one(func, i, &made, made[v.index()])))
    };
    let mut changed = false;
    for &b in cfg.rpo.iter().filter(|b| !cold[b.index()]) {
        let Some(t) = func.terminator(b).filter(|&t| matches!(func.inst(t), InstData::Brif { .. })) else { continue };
        for slot in 0..2 {
            let to = func.inst(t).successors()[slot].clone();
            let rare = cold[to.block.index()];
            if !out(b, to.block) || !to.args.iter().any(|&a| moves(func, a, rare)) {
                continue;
            }
            let way = func.create_block();
            func.blocks[way.index()].cold = rare;
            let at = func.layout.iter().position(|&x| x == to.block).filter(|_| !rare).unwrap_or(func.layout.len());
            let jump = func.make_inst(InstData::Jump { dest: to });
            func.blocks[way.index()].insts.push(jump);
            func.layout.insert(at, way);
            *func.insts[t.index()].successor_mut(slot) = BlockCall { block: way, args: ValueList::new() };
            changed = true;
        }
    }
    changed
}

/// How many loops are around what makes each value.
fn depths_made(func: &Function, cfg: &Cfg, depth: &[u32]) -> Vec<u32> {
    let mut made = vec![0; func.values.len()];
    for &b in &cfg.rpo {
        let block = &func.blocks[b.index()];
        block.params.iter().chain(block.insts.iter().flat_map(|&i| func.results(i))).for_each(|v| made[v.index()] = depth[b.index()]);
    }
    made
}

/// Whether `i`, with `deep` loops around it, keeps no more values than the one it makes: a constant is none,
/// and what comes from outside of the loop is there all through it anyway. `made` is from [`depths_made`].
fn takes_one(func: &Function, i: Inst, made: &[u32], deep: u32) -> bool {
    let mut kept = 0;
    func.inst(i).for_each_arg(|a| kept += usize::from(const_of(func, a).is_none() && made.get(a.index()).is_none_or(|&d| d >= deep)));
    kept <= 1
}

/// The shifts and sums that all code but the cold computes as part of an address, if at all.
fn in_addresses(func: &Function, cfg: &Cfg, cold: &[bool]) -> Vec<bool> {
    let mut free = vec![false; func.values.len()];
    for &b in cfg.rpo.iter().filter(|b| !cold[b.index()]) {
        for &i in &func.blocks[b.index()].insts {
            if let InstData::Binary { op, args: [_, y] } = *func.inst(i) {
                let r = func.results(i)[0];
                free[r.index()] = func.value_type(r) == Type::I64
                    && match op {
                        BinaryOp::Iadd => true,
                        BinaryOp::Ishl => const_of(func, y).is_some_and(|n| (1..=3).contains(&n)),
                        _ => false,
                    };
            }
        }
    }
    for &b in cfg.rpo.iter().filter(|b| !cold[b.index()]) {
        for &i in &func.blocks[b.index()].insts {
            let sum = |v: Value| match func.values[v.index()].def {
                ValueDef::Result(d, 0) => matches!(func.inst(d), InstData::Binary { op: BinaryOp::Iadd, .. }),
                _ => false,
            };
            match func.inst(i) {
                InstData::Load { addr, .. } | InstData::Prefetch { addr, .. } => free[addr.index()] &= sum(*addr),
                InstData::Store { addr, value, .. } => {
                    free[addr.index()] &= sum(*addr);
                    free[value.index()] = false;
                }
                InstData::Binary { op: BinaryOp::Iadd, args } => args.iter().for_each(|&a| free[a.index()] &= !sum(a)),
                d @ (InstData::Jump { .. } | InstData::Brif { .. }) => {
                    for c in d.successors().iter().filter(|c| !cold[c.block.index()]) {
                        c.args.iter().for_each(|a| free[a.index()] = false);
                    }
                }
                d => d.for_each_arg(|a| free[a.index()] = false),
            }
        }
    }
    free
}

fn sink_into_exits(func: &mut Function, cfg_slot: &mut Option<Cfg>) {
    func.resolve_aliases();
    let mut cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    if split_ways_out(func, &cfg) {
        cfg = Cfg::new(func);
    }
    sink_with(func, &cfg);
    *cfg_slot = Some(cfg);
}

fn sink_with(func: &mut Function, cfg: &Cfg) {
    let cold = crate::cfg::slow_paths(func, cfg);
    let depth = crate::cfg::loop_depths(func, cfg);
    if !cold.iter().any(|&c| c) && depth.iter().all(|&d| d == 0) {
        return;
    }
    let mut uses = UseLists {
        ranges: vec![(0, 0, 0); func.values.len()],
        items: Vec::new(),
    };
    for &b in &cfg.rpo {
        for &i in &func.blocks[b.index()].insts {
            func.inst(i).for_each_arg(|a| uses.ranges[a.index()].1 += 1);
        }
    }
    let mut total = 0u32;
    for r in &mut uses.ranges {
        r.0 = total;
        r.2 = r.1;
        total += r.1;
        r.1 = 0;
    }
    uses.items = vec![Block(0); total as usize];
    for &b in &cfg.rpo {
        for k in 0..func.blocks[b.index()].insts.len() {
            let i = func.blocks[b.index()].insts[k];
            func.inst(i).for_each_arg(|a| uses.push(a, b));
        }
    }
    let free = in_addresses(func, cfg, &cold);
    let made = depths_made(func, cfg, &depth);
    let mut gone = vec![false; func.insts.len()];
    let mut targets: Vec<Block> = Vec::new();
    for &b in cfg.rpo.iter().rev() {
        if cold[b.index()] {
            continue;
        }
        let mut any_gone = false;
        for k in (0..func.blocks[b.index()].insts.len()).rev() {
            let i = func.blocks[b.index()].insts[k];
            let data = func.inst(i);
            if !data.is_pure() || data.is_terminator() || func.results(i).len() != 1 {
                continue;
            }
            let r = func.results(i)[0];
            let at = uses.list(r);
            // What a loop computes for the code after it alone is computed there, unless more values would have
            // to be kept for that.
            let one = takes_one(func, i, &made, depth[b.index()]);
            let away = |u: Block| cold[u.index()] || one && depth[u.index()] < depth[b.index()];
            let stays = at.iter().any(|&u| u == b || !away(u));
            if at.is_empty() || (stays && !free[r.index()]) {
                continue;
            }
            targets.clear();
            for &u in at.iter().filter(|&&u| cold[u.index()] || !stays) {
                if !targets.contains(&u) {
                    targets.push(u);
                }
            }
            let data = data.clone();
            if !stays {
                data.for_each_arg(|a| uses.swap_remove_first(a, b));
            }
            for &u in &targets {
                let copy = func.make_inst(data.clone());
                func.copy_inst_meta(i, copy);
                let nv = func.results(copy)[0];
                if uses.ranges.len() <= nv.index() {
                    uses.grow_to(func.values.len());
                }
                for k in 0..func.blocks[u.index()].insts.len() {
                    let j = func.blocks[u.index()].insts[k];
                    func.insts[j.index()].map_args(|v| if v == r { nv } else { v });
                }
                let moved = uses.list(r).iter().filter(|&&x| x == u).count();
                uses.remove_all(r, u);
                for _ in 0..moved {
                    uses.push(nv, u);
                }
                data.for_each_arg(|a| uses.push(a, u));
                func.blocks[u.index()].insts.insert(0, copy);
            }
            gone[i.index()] = !stays;
            any_gone |= !stays;
        }
        if any_gone {
            func.blocks[b.index()].insts.retain(|i| !gone[i.index()]);
        }
    }
}
