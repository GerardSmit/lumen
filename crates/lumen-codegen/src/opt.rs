//! Mid-level optimizations over SSA.
//!
//! [`optimize`] uses [`OptLevel::Balanced`]. All levels simplify the control-flow graph,
//! fold constants and guards, number values in dominance order, forward loads and
//! eliminate dead code. The policy controls loop transformations, scalar promotion,
//! range analysis, vectorization and code growth. Drivers can use [`optimize_verified`]
//! to check their input and share the first control-flow analysis with the pipeline.

use crate::cfg::Cfg;
use crate::eval;
use crate::ir::*;
use lumen_common::fasthash::FastMap;

mod flow;
mod gather;
pub(crate) mod induction;
mod integers;
pub use induction::narrow_float_counters;
pub(crate) mod memory;
mod ranges;
mod reload;
mod scalar;
mod sets;
mod stats;
mod sums;
mod table;
mod thread;
#[cfg(test)]
mod tests;
mod vector;
pub use stats::OptStats;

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
    let stats = pipeline(func, level, simd128, None, wanted)?;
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
    let cfg = crate::verify::verify_and_cfg(func).map_err(|e| format!("verify: {e}"))?;
    let stats = pipeline(func, level, simd128, Some(cfg), &|| true).expect("a pipeline that goes to its end");
    crate::verify::verify(func).map_err(|e| format!("verify after optimize: {e}"))?;
    Ok(stats)
}

fn pipeline(func: &mut Function, level: OptLevel, simd128: bool, mut cfg: Option<Cfg>, wanted: &dyn Fn() -> bool) -> Option<OptStats> {
    let mut stats = stats::Stats::new(func, level);
    macro_rules! pass {
        ($name:literal, $expr:expr) => {{
            let result = $expr;
            stats.pass(func, $name);
            if !wanted() {
                return None;
            }
            result
        }};
    }
    let speed = matches!(level, OptLevel::Balanced | OptLevel::Speed);
    let fast = level == OptLevel::Fast;
    let grow_to = crate::version::growth_limit(crate::version::live_insts(func));
    // CFG and natural loops are valid until a pass changes an edge, or the order of a block's.
    if pass!("invert", invert_negated_branches(func)) {
        cfg = None;
    }
    pass!("reachable", {
        if fast && cfg.is_none() {
            remove_unreachable(func);
        } else {
            drop_unreachable(func, &mut cfg);
        }
    });
    if !fast {
        pass!("reducible", crate::reducible::split_entries_cached(func, &mut cfg));
    }
    if matches!(level, OptLevel::Speed | OptLevel::Size) {
        pass!("scalar", scalar::promote(func, &mut cfg));
    }
    pass!("params", simplify_params_with(func, cfg.as_ref(), true));
    if !fast {
        pass!("narrow", narrow_params(func));
    }
    pass!("gvn", gvn_cached(func, &mut cfg));
    // GVN invalidates cfg only after a terminator changes.
    let mut dirty = cfg.is_none() && pass!("reachable", if fast { remove_unreachable(func) } else { drop_unreachable(func, &mut cfg) });
    dirty |= pass!("params", simplify_params_with(func, cfg.as_ref(), false));
    if speed && pass!("thread", thread::thread(func, &mut cfg)) {
        pass!("gvn", gvn_cached(func, &mut cfg));
        if cfg.is_none() {
            pass!("reachable", drop_unreachable(func, &mut cfg));
        }
        pass!("params", simplify_params_with(func, cfg.as_ref(), false));
        dirty = true;
    }
    if !fast {
        dirty |= pass!("narrow", narrow_params(func));
        pass!("compact", compact(func, &mut cfg, &mut []));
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
                    pass!("reachable", drop_unreachable(func, &mut cfg));
                }
                pass!("params", simplify_params_with(func, cfg.as_ref(), false));
                dirty = true;
            }
        }
        if speed && loops && pass!("unroll", crate::unroll::unroll_cached(func, &mut cfg)) {
            pass!("params", simplify_params_with(func, cfg.as_ref(), true));
            pass!("gvn", gvn_cached(func, &mut cfg));
            if cfg.is_none() {
                pass!("reachable", drop_unreachable(func, &mut cfg));
            }
            pass!("params", simplify_params_with(func, cfg.as_ref(), false));
            dirty = true;
        }
        if loops {
            // A load of what the iteration stored before takes the stored value, so that the
            // loop passes see where it comes from.
            let forwarded = speed && pass!("forward", forward_loads(func, &mut cfg, level));
            if speed && pass!("reload", reload::reload(func, &mut cfg)) | forwarded {
                pass!("gvn", gvn_cached(func, &mut cfg));
                if cfg.is_none() {
                    pass!("reachable", drop_unreachable(func, &mut cfg));
                }
                pass!("params", simplify_params_with(func, cfg.as_ref(), false));
                dirty = true;
            }
            let graph = cfg.get_or_insert_with(|| Cfg::new(func));
            crate::cfg::warm_only_ways(func, graph);
            dirty |= pass!("licm", crate::licm::licm_cached(func, &mut cfg));
            if speed {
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
                        pass!("reachable", drop_unreachable(func, &mut cfg));
                        pass!("params", simplify_params_with(func, cfg.as_ref(), false));
                        pass!("forward", forward_loads(func, &mut cfg, level));
                        if pass!("reload", reload::reload(func, &mut cfg)) {
                            pass!("forward", forward_loads(func, &mut cfg, level));
                        }
                        pass!("params", simplify_params_with(func, cfg.as_ref(), false));
                        pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                        // Reads that nothing uses any more keep memory out of values.
                        pass!("dce", dce_with(func, cfg.as_ref()));
                        pass!("compact", compact(func, &mut cfg, &mut copies));
                    }
                    let mut promoted = pass!("promote", crate::promote::promote_loops(func, &mut cfg));
                    // Not before, as an iteration has fewer tests now. What the copies read by their
                    // number is invariant in the loop around them, for the next round.
                    promoted |= pass!("peel", crate::unroll::peel(func, &mut cfg));
                    let summed = pass!("sums", sums::test_terms(func, &mut cfg));
                    if !promoted && !versioned && !summed {
                        break;
                    }
                    dirty = true;
                    // What a word holds decides guards on it, which then frees more to move.
                    for _ in 0..2 {
                        pass!("params", simplify_params_with(func, cfg.as_ref(), true));
                        pass!("gvn", gvn_cached(func, &mut cfg));
                        if cfg.is_none() {
                            pass!("reachable", drop_unreachable(func, &mut cfg));
                        }
                        if !pass!("settle", crate::settle::settle_guards(func, &mut cfg, &copies)) {
                            break;
                        }
                        pass!("reachable", drop_unreachable(func, &mut cfg));
                        pass!("params", simplify_params_with(func, cfg.as_ref(), false));
                        pass!("licm", crate::licm::licm_cached(func, &mut cfg));
                    }
                    if !promoted {
                        break;
                    }
                }
                dirty |= pass!("unpack", unpack_params(func));
                // What nothing reads any more would still take numbers for floating-point ones.
                pass!("dce", dce_with(func, cfg.as_ref()));
                dirty |= pass!("whole", induction::follow_whole_counters(func, &mut cfg, &copies));
                dirty |= pass!("integers", integers::keep_integers(func, &mut cfg, &copies));
                dirty |= pass!("starts", integers::bound_starts(func, &mut cfg, &copies));
                dirty |= pass!("unswitch", crate::unswitch::unswitch(func, &mut cfg, &copies));
            }
        }
    }
    dirty |= !fast && pass!("forward", forward_loads(func, &mut cfg, level));
    dirty |= speed && pass!("unpack", unpack_params(func));
    // One address that was read twice is one value now, with what was stored there.
    if speed && pass!("reload", reload::reload(func, &mut cfg)) {
        dirty = true;
        pass!("forward", forward_loads(func, &mut cfg, level));
    }
    if !fast {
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
            pass!("reachable", drop_unreachable(func, &mut cfg));
        }
        pass!("params", simplify_params_with(func, cfg.as_ref(), false));
    }
    // Loops have their copies: what one of them passes on is constant now.
    if speed && pass!("implied", thread::drop_implied(func, &mut cfg)) | pass!("thread", thread::thread(func, &mut cfg)) {
        pass!("gvn", gvn_cached(func, &mut cfg));
        if cfg.is_none() {
            pass!("reachable", drop_unreachable(func, &mut cfg));
        }
        pass!("params", simplify_params_with(func, cfg.as_ref(), false));
    }
    if level == OptLevel::Speed && simd128 {
        pass!("vectorize", vector::vectorize(func));
    }
    if speed && func.layout.len() > 1 {
        pass!("sink", sink_into_exits(func, &mut cfg));
    }
    if !fast && func.layout.len() > 1 {
        let graph = cfg.get_or_insert_with(|| Cfg::new(func));
        pass!("flow", flow::simplify(func, graph, level));
        cfg = None;
    }
    pass!("dce", dce_with(func, cfg.as_ref()));
    if speed && pass!("gather", gather::gather(func, &mut cfg)) {
        pass!("reachable", remove_unreachable(func));
    }
    if speed {
        pass!("tops", compare_tops(func));
        pass!("join", join_compares(func));
    }
    if !fast {
        pass!("compact", compact(func, &mut cfg, &mut []));
    }
    Some(stats.finish())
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

/// `brif (b ^ 1), T, E` on a 0/1 value `b` becomes `brif b, E, T`, so backends can branch on
/// the flags that produced `b` (a compare, an overflow flag) instead of materializing it. The
/// edge set is unchanged; only the successor order is.
pub fn invert_negated_branches(func: &mut Function) -> bool {
    let is_bool = |func: &Function, v: Value| match func.values[func.resolve(v).index()].def {
        ValueDef::Result(i, n) => match func.inst(i) {
            InstData::IntCmp { .. } | InstData::FloatCmp { .. } => n == 0,
            InstData::Unary {
                op: UnaryOp::Eqz, ..
            } => n == 0,
            InstData::CheckedBinary { .. } => n == 1,
            _ => false,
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
        let InstData::Binary {
            op: BinaryOp::Bxor,
            args: [l, r],
        } = *func.inst(x)
        else {
            continue;
        };
        let inner = match (const_of(func, l), const_of(func, r)) {
            (_, Some(1)) if is_bool(func, l) => l,
            (Some(1), _) if is_bool(func, r) => r,
            _ => continue,
        };
        if let InstData::Brif { cond, then, else_ } = &mut func.insts[t.index()] {
            *cond = inner;
            std::mem::swap(then, else_);
            changed = true;
        }
    }
    changed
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

/// [`remove_unreachable`] with the graph in `slot`, which is made when there is none.
fn drop_unreachable(func: &mut Function, slot: &mut Option<Cfg>) -> bool {
    let cfg = slot.get_or_insert_with(|| Cfg::new(func));
    if func.layout.len() == cfg.rpo.len() {
        return false;
    }
    func.layout.retain(|&b| cfg.is_reachable(b));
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
    let InstData::Brif { cond, then, else_ } = func.inst(func.terminator(pred)?) else {
        return None;
    };
    let taken = then.block == b;
    (taken != (else_.block == b)).then_some((*cond, taken))
}

/// Every block's incoming branch edges as (terminator, successor slot), in one allocation.
struct Incoming {
    ranges: Vec<(u32, u32)>,
    edges: Vec<(Inst, u32)>,
}

impl Incoming {
    fn of(&self, b: Block) -> &[(Inst, u32)] {
        let (start, len) = self.ranges[b.index()];
        &self.edges[start as usize..(start + len) as usize]
    }
}

fn incoming_all(func: &Function) -> Incoming {
    let mut ranges = vec![(0u32, 0u32); func.blocks.len()];
    for &b in &func.layout {
        if let Some(t) = func.terminator(b) {
            for c in func.inst(t).successors() {
                ranges[c.block.index()].1 += 1;
            }
        }
    }
    let mut total = 0u32;
    for r in &mut ranges {
        r.0 = total;
        total += r.1;
        r.1 = 0;
    }
    let mut edges = vec![(Inst(0), 0u32); total as usize];
    for &b in &func.layout {
        if let Some(t) = func.terminator(b) {
            for (i, c) in func.inst(t).successors().iter().enumerate() {
                let r = &mut ranges[c.block.index()];
                edges[(r.0 + r.1) as usize] = (t, i as u32);
                r.1 += 1;
            }
        }
    }
    Incoming { ranges, edges }
}

/// The branch edges into the blocks: found by way of the graph when that is at hand.
enum Edges<'a> {
    Graph(&'a Cfg),
    Listed(Incoming),
}

impl<'a> Edges<'a> {
    /// `cfg` describes `func`, if there is one.
    fn new(func: &Function, cfg: Option<&'a Cfg>) -> Edges<'a> {
        match cfg {
            Some(cfg) if cfg.rpo.len() == func.layout.len() => Edges::Graph(cfg),
            _ => Edges::Listed(incoming_all(func)),
        }
    }

    /// Every edge into `b`: the terminator, the successor slot, and what it passes.
    #[inline]
    fn each(&self, func: &Function, b: Block, mut f: impl FnMut(Inst, u32, &ValueList)) {
        match self {
            Edges::Graph(cfg) => {
                for &p in &cfg.preds[b.index()] {
                    let t = func.terminator(p).expect("a predecessor ends in a branch");
                    for (slot, c) in func.inst(t).successors().iter().enumerate() {
                        if c.block == b {
                            f(t, slot as u32, &c.args);
                        }
                    }
                }
            }
            Edges::Listed(all) => {
                for &(t, slot) in all.of(b) {
                    f(t, slot, &func.inst(t).successors()[slot as usize].args);
                }
            }
        }
    }

    fn list(&self, func: &Function, b: Block, to: &mut Vec<(Inst, u32)>) {
        to.clear();
        self.each(func, b, |t, slot, _| to.push((t, slot)));
    }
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
    simplify_params_with(func, None, false)
}

/// [`simplify_params`] with the graph, if there is one, which describes `func`. `later`: what comes next
/// follows aliases itself, so that they may stay in the operands.
fn simplify_params_with(func: &mut Function, cfg: Option<&Cfg>, later: bool) -> bool {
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
    let edges = Edges::new(func, cfg);
    let (mut found, open) = SameParams::new(func, &work, &edges);
    if !open.is_empty() {
        found.solve(&open, 0);
    }
    let mut any_change = false;
    let mut drop: Vec<bool> = Vec::new();
    let mut into: Vec<(Inst, u32)> = Vec::new();
    let mut at = 0;
    for &b in &work {
        let n = func.blocks[b.index()].params.len();
        drop.clear();
        drop.extend((at..at + n).map(|p| found.is[p] != found.params[p]));
        if drop.contains(&true) {
            for p in (at..at + n).filter(|&p| drop[p - at]) {
                func.replace_uses(found.params[p], found.is[p]);
            }
            edges.list(func, b, &mut into);
            remove_params(func, b, &drop, &into);
            any_change = true;
        }
        at += n;
    }
    if any_change && !later {
        func.resolve_aliases();
    }
    any_change
}

/// What [`simplify_params`] knows of the parameters, numbered in block order. Groups of parameters
/// that pass values to each other are looked at after what they are given from outside.
struct SameParams {
    params: Vec<Value>,
    /// The value each parameter always holds: itself while no other is known.
    is: Vec<Value>,
    /// By value: 1 + the number of the parameter it is, 0 for others.
    number: Vec<u32>,
    /// By parameter that takes more than a look: where its arguments start and end in `args`.
    from: Vec<(u32, u32)>,
    args: Vec<Value>,
    /// By parameter: the set being looked at that it is in, 0 for none.
    set: Vec<u32>,
    sets: u32,
    /// By parameter, within its set: the order it was reached in, from 1.
    order: Vec<u32>,
    low: Vec<u32>,
}

/// Groups within groups that are looked at, at most.
const MAX_GROUPS: usize = 16;

impl SameParams {
    /// Settle the parameters that are given only values settled by then: one of those, or several. The
    /// numbers of the others are returned.
    fn new(func: &Function, work: &[Block], edges: &Edges) -> (SameParams, Vec<u32>) {
        const NONE: Value = Value(u32::MAX);
        /// What a parameter is given: one value, several, or also that of a parameter not settled yet.
        #[derive(Clone, Copy)]
        struct Given {
            one: Value,
            several: bool,
            open: bool,
        }
        let params: Vec<Value> = work.iter().flat_map(|b| &func.blocks[b.index()].params).copied().collect();
        let mut number = vec![0; func.values.len()];
        for (n, p) in params.iter().enumerate() {
            number[p.index()] = n as u32 + 1;
        }
        let mut is = params.clone();
        let mut settled = vec![false; params.len()];
        let mut open: Vec<u32> = Vec::new();
        let mut from = Vec::new();
        let mut args = Vec::new();
        let mut given: Vec<Given> = Vec::new();
        let mut at = 0;
        for &b in work {
            given.clear();
            given.resize(func.blocks[b.index()].params.len(), Given { one: NONE, several: false, open: false });
            edges.each(func, b, |_, _, passed| {
                for (k, (g, &a)) in given.iter_mut().zip(passed).enumerate().filter(|(_, (g, _))| !g.several) {
                    let a = func.resolve(a);
                    let v = match number[a.index()] as usize {
                        0 => a,
                        q if q - 1 == at + k => continue,
                        q if settled[q - 1] => is[q - 1],
                        _ => {
                            g.open = true;
                            continue;
                        }
                    };
                    g.several = g.one != NONE && g.one != v;
                    g.one = v;
                }
            });
            for (k, g) in given.iter().enumerate() {
                let p = at + k;
                if g.several || !g.open {
                    settled[p] = true;
                    if !g.several && g.one != NONE {
                        is[p] = g.one;
                    }
                    continue;
                }
                from.resize(params.len(), (0, 0));
                let start = args.len() as u32;
                edges.each(func, b, |_, _, passed| args.push(func.resolve(passed[k])));
                from[p] = (start, args.len() as u32);
                open.push(p as u32);
            }
            at += given.len();
        }
        let n = if open.is_empty() { 0 } else { params.len() };
        (SameParams { is, params, number, from, args, set: vec![0; n], sets: 0, order: vec![0; n], low: vec![0; n] }, open)
    }

    fn args_of(&self, p: u32) -> std::ops::Range<usize> {
        let (start, end) = self.from[p as usize];
        start as usize..end as usize
    }

    /// The number of the parameter `args[a]` is when it is in `set`.
    fn inside(&self, a: usize, set: u32) -> Option<u32> {
        let p = self.number[self.args[a].index()].checked_sub(1)?;
        (self.set[p as usize] == set).then_some(p)
    }

    /// Strongly connected groups of `members`, those they take values from first (Tarjan).
    fn solve(&mut self, members: &[u32], deep: usize) {
        self.sets += 1;
        let set = self.sets;
        for &p in members {
            self.set[p as usize] = set;
            self.order[p as usize] = 0;
        }
        let mut reached = 0;
        let mut open: Vec<u32> = Vec::new();
        let mut path: Vec<(u32, usize)> = Vec::new();
        for &root in members {
            if self.order[root as usize] != 0 || self.set[root as usize] != set {
                continue;
            }
            path.push((root, self.args_of(root).start));
            while let Some(&mut (p, ref mut next)) = path.last_mut() {
                let at = p as usize;
                if self.order[at] == 0 {
                    reached += 1;
                    self.order[at] = reached;
                    self.low[at] = reached;
                    open.push(p);
                }
                let a = *next;
                if a < self.args_of(p).end {
                    *next += 1;
                    if let Some(q) = self.inside(a, set) {
                        match self.order[q as usize] {
                            0 => path.push((q, self.args_of(q).start)),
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
                    let group = open.split_off(start);
                    self.settle(&group, deep);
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
            let mut given = false;
            for a in self.args_of(p) {
                if self.inside(a, set).is_some() {
                    continue;
                }
                given = true;
                let a = self.args[a];
                let v = match self.number[a.index()].checked_sub(1) {
                    Some(q) => self.is[q as usize],
                    None => a,
                };
                one &= *same.get_or_insert(v) == v;
            }
            if !given {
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

/// Carry an F64 block parameter as an I32 when every incoming argument is `FromSint` of an
/// I32 (or the parameter itself, around a loop): the conversion moves to the top of the block,
/// where GVN can see that the value is an exact integer. Iterates to a fixpoint, since a
/// narrowed parameter's conversion can make another parameter's arguments qualify.
fn narrow_params(func: &mut Function) -> bool {
    let entry = func.entry();
    if !func.layout.iter().skip(1).any(|b| {
        func.blocks[b.index()]
            .params
            .iter()
            .any(|&v| func.value_type(v) == Type::F64)
    }) {
        return false;
    }
    let mut any_change = false;
    for _ in 0..8 {
        let incoming = incoming_all(func);
        let mut changed = false;
        for bi in 0..func.layout.len() {
            let b = func.layout[bi];
            if b == entry || incoming.of(b).is_empty() {
                continue;
            }
            let params = &func.blocks[b.index()].params;
            if !params.iter().any(|&v| func.value_type(v) == Type::F64) {
                continue;
            }
            let old_params = params.clone();
            let mut drop = vec![false; old_params.len()];
            let mut narrowed: Vec<(usize, Value)> = Vec::new();
            for (i, &p) in old_params.iter().enumerate() {
                if func.value_type(p) != Type::F64 {
                    continue;
                }
                let qualifies = incoming.of(b).iter().all(|&(t, slot)| {
                    let a = func.resolve(func.inst(t).successors()[slot as usize].args[i]);
                    a == p || func.exact_i32_source(a).is_some()
                });
                let carries_value = incoming.of(b).iter().any(|&(t, slot)| {
                    func.resolve(func.inst(t).successors()[slot as usize].args[i]) != p
                });
                if !qualifies || !carries_value {
                    continue;
                }
                let narrow = func.append_block_param(b, Type::I32);
                for &(t, slot) in incoming.of(b) {
                    let a = func.resolve(func.inst(t).successors()[slot as usize].args[i]);
                    let arg = if a == p {
                        narrow
                    } else {
                        func.exact_i32_source(a).unwrap()
                    };
                    func.insts[t.index()].successor_mut(slot as usize).args.push(arg);
                }
                drop[i] = true;
                narrowed.push((i, narrow));
            }
            if narrowed.is_empty() {
                continue;
            }
            drop.resize(func.blocks[b.index()].params.len(), false);
            for (at, &(i, narrow)) in narrowed.iter().enumerate() {
                let widen = func.make_inst(InstData::Convert {
                    op: ConvOp::FromSint,
                    to: Type::F64,
                    arg: narrow,
                });
                func.blocks[b.index()].insts.insert(at, widen);
                func.replace_uses(old_params[i], func.results(widen)[0]);
            }
            remove_params(func, b, &drop, incoming.of(b));
            changed = true;
        }
        func.resolve_aliases();
        any_change |= changed;
        if !changed {
            break;
        }
    }
    any_change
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
fn remove_in_order(insts: &mut Vec<Inst>, mut removed: &[Inst]) {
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

const KNOWN_CAP: usize = 32;

/// What memory is known to hold at a point of a block, oldest first.
#[derive(Default)]
struct Held {
    all: Vec<Known>,
    /// The first ones have been given up.
    from: usize,
    /// Whether it is no longer what the block started with.
    touched: bool,
}

impl Held {
    fn facts(&self) -> &[Known] {
        &self.all[self.from..]
    }

    fn start(&mut self, with: &[Known]) {
        self.all.clear();
        self.all.extend_from_slice(with);
        (self.from, self.touched) = (0, false);
    }

    fn push(&mut self, fact: Known) {
        if self.all.len() - self.from == KNOWN_CAP {
            self.from += 1;
        }
        self.all.push(fact);
        self.touched = true;
    }

    fn retain(&mut self, mut keep: impl FnMut(&Known) -> bool) {
        let mut to = self.from;
        for k in self.from..self.all.len() {
            if keep(&self.all[k]) {
                self.all[to] = self.all[k];
                to += 1;
            }
        }
        self.touched |= to != self.all.len();
        self.all.truncate(to);
    }

    /// Keep what `other` has as well. (Mostly in the same order.)
    fn keep_common(&mut self, other: &[Known]) {
        let mut at = 0;
        self.retain(|e| {
            let found = other[at..].iter().position(|o| o == e).map(|k| at + k);
            let found = found.or_else(|| other[..at].iter().position(|o| o == e));
            if let Some(k) = found {
                at = k + 1;
            }
            found.is_some()
        });
    }
}

/// What memory is known to hold at the end of each block.
struct Ends {
    all: Vec<Known>,
    /// By block: from where to where in `all`, and whether no other block has that part as well.
    at: Vec<(u32, u32, bool)>,
}

impl Ends {
    fn of(&self, b: Block) -> &[Known] {
        let (start, end, _) = self.at[b.index()];
        &self.all[start as usize..end as usize]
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
        InstData::Store { .. } => func.mem_flags(Inst(i as u32)).writeback,
        _ => false,
    }) {
        return false;
    }
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let local = level == OptLevel::Fast;
    let mut ends = Ends { all: Vec::new(), at: if local { Vec::new() } else { vec![(0, 0, false); func.blocks.len()] } };
    let mut known = Held::default();
    let mut changed = false;
    let mut removed: Vec<Inst> = Vec::new();
    let mut join_budget = 16;
    for &b in &cfg.rpo {
        let preds = &cfg.preds[b.index()];
        let mut merge = false;
        // The block that this one starts with all facts of.
        let mut same = None;
        // Duplicate edges from one predecessor have the same memory state.
        match preds {
            &[p] if !local && cfg.rpo_index[p.index()] < cfg.rpo_index[b.index()] => {
                known.start(ends.of(p));
                same = Some(p);
            }
            &[p, ref rest @ ..] if !local && preds.iter().all(|q| cfg.rpo_index[q.index()] < cfg.rpo_index[b.index()]) => {
                // A fact must have the same SSA value, access and effect metadata
                // on *every* edge. Never import facts from a loop backedge.
                merge = level == OptLevel::Speed && preds.len() <= 4;
                known.start(ends.of(p));
                same = Some(p);
                let range = |b: Block| (ends.at[b.index()].0, ends.at[b.index()].1);
                for &q in rest.iter().filter(|&&q| range(q) != range(p)) {
                    known.keep_common(ends.of(q));
                    if known.facts().is_empty() {
                        break;
                    }
                }
            }
            _ => known.start(&[]),
        }
        removed.clear();
        for k in 0..func.blocks[b.index()].insts.len() {
            let inst = func.blocks[b.index()].insts[k];
            match *func.inst(inst) {
                InstData::Load { kind, addr, offset } => {
                    let result = func.results(inst)[0];
                    let flags = func.mem_flags(inst);
                    let (addr, offset) = memory::address(func, addr, offset, func.cell(flags.class));
                    let (mut hit, mut wide) = (None, None);
                    for e in known.facts().iter().filter(|e| e.addr == addr && e.offset == offset) {
                        if e.kind == kind {
                            hit = Some(e.value);
                            break;
                        }
                        if wide.is_none() && memory::WIDE.contains(&e.kind) {
                            wide = Some((e.kind, e.value));
                        }
                    }
                    if let Some(value) = hit {
                        let value = func.resolve(value);
                        func.replace_uses(result, value);
                        removed.push(inst);
                        changed = true;
                    } else {
                        if let Some(v) = wide.and_then(|(held, value)| memory::narrowed(func, inst, kind, held, value)) {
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
                            if let Some(v) = memory::join_value(func, &ends, preds, b, &fact) {
                                fact.value = v;
                                func.replace_uses(result, v);
                                removed.push(inst);
                                changed = true;
                                join_budget -= 1;
                            }
                        }
                        known.push(fact);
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
                    known.retain(|e| {
                        // Compare SSA identities, never floating equality (signed
                        // zero and NaN payloads matter). Keep the original fact
                        // without extending it past any possible clobber.
                        if flags.writeback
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
                        e.readonly
                            || (class.is_known()
                                && e.class.is_known()
                                && !class.may_alias(e.class))
                            || e.addr == addr && memory::disjoint(
                                func.value_type(addr), offset, kind.bytes(), cell, e.offset, e.kind.bytes(),
                            )
                    });
                    if unchanged {
                        removed.push(inst);
                        continue;
                    }
                    if store_forwards(func, kind, value) {
                        known.push(Known {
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
                    known.retain(|e| e.readonly || !writes.may_touch(e.class));
                }
                ref d if d.is_pure() || d.is_terminator() => {}
                _ => {
                    merge = false;
                    known.retain(|_| false);
                }
            }
        }
        remove_in_order(&mut func.blocks[b.index()].insts, &removed);
        if local {
            continue;
        }
        if let Some(p) = same.filter(|_| !known.touched) {
            ends.at[p.index()].2 = false;
            ends.at[b.index()] = ends.at[p.index()];
            continue;
        }
        // Where the only block after `p` is this one, nothing reads what was known there again.
        if let Some(p) = same.filter(|p| preds.len() == 1 && cfg.succs[p.index()].len() == 1) {
            let (start, end, own) = ends.at[p.index()];
            if own && end as usize == ends.all.len() {
                ends.all.truncate(start as usize);
            }
        }
        let start = ends.all.len() as u32;
        ends.all.extend_from_slice(known.facts());
        ends.at[b.index()] = (start, ends.all.len() as u32, true);
    }
    func.resolve_aliases();
    *cfg_slot = Some(cfg);
    changed
}

pub(crate) fn const_of(func: &Function, v: Value) -> Option<u64> {
    match func.values[func.resolve(v).index()].def {
        ValueDef::Result(inst, 0) => match func.inst(inst) {
            InstData::Iconst { ty, imm } => Some(eval::iconst(*ty, *imm)),
            InstData::F32const { bits } => Some(*bits as u64),
            InstData::F64const { bits } => Some(*bits),
            _ => None,
        },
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

/// A test of a 0 or 1: the value tested, and whether the test says the same as it.
fn tested_truth(func: &Function, data: &InstData) -> Option<(Value, bool)> {
    let InstData::IntCmp { cc: cc @ (IntCC::Eq | IntCC::Ne), args: [a, b] } = *data else { return None };
    let (x, c) = match (const_of(func, a), const_of(func, b)) {
        (None, Some(c @ (0 | 1))) => (a, c),
        (Some(c @ (0 | 1)), None) => (b, c),
        _ => return None,
    };
    is_truth(func, x, 4).then_some((x, (cc == IntCC::Eq) == (c == 1)))
}

/// An identity that makes `inst` equal to one of its operands.
fn identity(func: &Function, data: &InstData) -> Option<Value> {
    use BinaryOp::*;
    if let Some(x) = negated(func, data) {
        let ValueDef::Result(i, 0) = func.values[func.resolve(x).index()].def else { return None };
        return negated(func, func.inst(i));
    }
    if let Some((x, true)) = tested_truth(func, data) {
        return (func.value_type(x) == Type::I32).then_some(x);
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
                Imul | Band if cb == Some(0) => Some(*b),
                Imul | Band if ca == Some(0) => Some(*a),
                Bor if cb == Some(ones) => Some(*b),
                Bor if ca == Some(ones) => Some(*a),
                Imul if cb == Some(1) => Some(*a),
                Imul if ca == Some(1) => Some(*b),
                Sdiv | Udiv if cb == Some(1) => Some(*a),
                Band if cb == Some(ones) => Some(*a),
                Band if ca == Some(ones) => Some(*b),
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
        _ => None,
    }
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
    let field = |v: Value| match f.values[f.resolve(v).index()].def {
        ValueDef::Result(inst, 0) => Some(f.inst(inst).clone()),
        _ => None,
    };
    let InstData::Binary { op: BinaryOp::Band, args: [x, m] } = field(v)? else { return None };
    let (x, m) = match (const_of(f, m), const_of(f, x)) {
        (Some(m), _) => (x, m),
        (None, Some(k)) => (m, k),
        _ => return None,
    };
    let InstData::Binary { op: BinaryOp::Ushr, args: [y, k] } = field(x)? else { return None };
    let k = const_of(f, k)?;
    if !(1..64).contains(&k) || m >= 1u64 << (63 - k) {
        return None;
    }
    let InstData::Convert { op: ConvOp::Bitcast, to: Type::I64, arg: n } = field(y)? else { return None };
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

/// Exact integer strength reductions. Keep signed division/remainder for the
/// target unless the sign is proved: rounding towards zero differs from shift.
fn reduce(f: &mut Function, i: Inst, constants: &mut Constants) {
    use BinaryOp::*;
    if let InstData::IntCmp { args: [a, b], .. } | InstData::FloatCmp { args: [a, b], .. } = *f.inst(i) {
        if const_of(f, a).is_some() == const_of(f, b).is_some() {
            if let (InstData::IntCmp { cc, .. }, true) = (f.inst(i), a == b) {
                f.insts[i.index()] = const_data(Type::I32, eval::icmp(*cc, f.value_type(a), 0, 0));
            }
            return;
        }
    }
    if let Some((cond, either)) = chosen_compare(f, f.inst(i)) {
        f.insts[i.index()] = match either {
            Ok(r) => const_data(Type::I32, r),
            Err(cc) => InstData::IntCmp { cc, args: [cond, constants.get(f, Type::I32, 0)] },
        };
        return;
    }
    if let Some((x, false)) = tested_truth(f, f.inst(i)) {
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
        InstData::IntCmp { cc, args: [a, b] } => {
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

/// `data`, which is pure or a load, as a key: the same for what computes the same. Commutative operands are
/// ordered, constants to the right.
fn key_of(func: &Function, data: &InstData) -> Option<table::Key> {
    let head = |kind: u64, op: u64| kind | op << 8;
    let pair = |[a, b]: [Value; 2]| u64::from(a.0) | u64::from(b.0) << 32;
    let turned = |[a, b]: [Value; 2]| match (const_of(func, a).is_some(), const_of(func, b).is_some()) {
        (true, false) => true,
        (false, true) => false,
        _ => a > b,
    };
    Some(match *data {
        InstData::Binary { op, args: [a, b] } => {
            let args = if op.is_commutative() && turned([a, b]) { [b, a] } else { [a, b] };
            [head(1, op as u64), pair(args), 0]
        }
        InstData::IntCmp { cc, args: [a, b] } => {
            let (cc, args) = if turned([a, b]) { (cc.swap(), [b, a]) } else { (cc, [a, b]) };
            [head(2, cc as u64), pair(args), 0]
        }
        InstData::FloatCmp { cc, args } => [head(3, cc as u64), pair(args), 0],
        InstData::Select { cond, if_true, if_false } => [head(4, 0), pair([if_true, if_false]), cond.0.into()],
        InstData::Convert { op, to, arg } => [head(5, op as u64) | (to as u64) << 16, arg.0.into(), 0],
        InstData::Unary { op, arg } => [head(6, op as u64), arg.0.into(), 0],
        InstData::Iconst { ty, imm } => [head(7, ty as u64), imm as u64, 0],
        InstData::F32const { bits } => [head(8, 0), bits.into(), 0],
        InstData::F64const { bits } => [head(9, 0), bits, 0],
        InstData::Load { kind, addr, offset } => [head(10, kind as u64), addr.0.into(), offset as u64],
        InstData::VectorBinary { op, args } => [head(11, op as u64), pair(args), 0],
        InstData::Vzero => [head(12, 0), 0, 0],
        InstData::Vconst { lo, hi } => [head(13, 0), lo, hi],
        InstData::Vsplat { lane, arg } => [head(14, lane as u64), arg.0.into(), 0],
        InstData::Vextract { lane, idx, arg } => [head(15, lane as u64) | u64::from(idx) << 16, arg.0.into(), 0],
        _ => return None,
    })
}

/// Dominator-scoped global value numbering with folding.
pub fn gvn(func: &mut Function) {
    gvn_cached(func, &mut None);
}

/// [`gvn`] over `cfg` when present (it must describe `func`); afterwards `cfg` is `None` if
/// the pass changed a terminator, and otherwise still describes `func`.
fn gvn_cached(func: &mut Function, cfg_slot: &mut Option<Cfg>) {
    let cfg = cfg_slot.take().unwrap_or_else(|| Cfg::new(func));
    let children = cfg.cached_dom_children();
    let mut constants = Constants::default();
    let placed: usize = func.layout.iter().map(|b| func.blocks[b.index()].insts.len()).sum();
    let mut table = table::Table::with_room(placed / 2);
    // SSA ids are dense. Allocate one byte per value only on the first
    // useful assumption, and roll it back with the expression table.
    let mut facts: Vec<Option<bool>> = Vec::new();
    let mut fact_log: Vec<Value> = Vec::new();
    let mut sets = sets::Sets::default();
    let mut terminators_changed = false;
    enum Step {
        Enter(Block),
        Leave(usize, usize),
    }
    let mut stack = vec![Step::Enter(func.entry())];
    let mut removed: Vec<Inst> = Vec::new();
    while let Some(step) = stack.pop() {
        let b = match step {
            Step::Leave(fact_mark, set_mark) => {
                sets.undo(set_mark);
                for v in fact_log.drain(fact_mark..) {
                    facts[v.index()] = None;
                }
                continue;
            }
            Step::Enter(b) => b,
        };
        let span = cfg.dom_span(b);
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
            if func.has_pending_aliases() {
                func.resolve_args(inst);
            }
            match func.inst(inst) {
                data @ (InstData::Iconst { .. } | InstData::F32const { .. } | InstData::F64const { .. } | InstData::Load { .. }) => {
                    // A readonly load equals any dominating load of the same location.
                    if matches!(data, InstData::Load { .. }) && !func.mem_flags(inst).readonly {
                        continue;
                    }
                    let result = func.results(inst)[0];
                    if let Some(v) = key_of(func, data).and_then(|key| table.get_or_insert(key, result, span)) {
                        func.replace_uses(result, v);
                        removed.push(inst);
                    }
                    continue;
                }
                InstData::Store { .. }
                | InstData::Call { .. }
                | InstData::CallIndirect { .. }
                | InstData::Prefetch { .. }
                | InstData::Return { .. }
                | InstData::Trap { .. } => continue,
                InstData::Jump { .. } => {
                    carry_facts(func, inst, &facts, &mut constants);
                    continue;
                }
                InstData::Brif { .. } => carry_facts(func, inst, &facts, &mut constants),
                _ => {}
            }
            // Recover an exact integer without an FP conversion when bit
            // operations or array indexing consume an unboxed local.
            if let InstData::Convert {
                op: op @ (ConvOp::ToJsInt32 | ConvOp::ToSintSat | ConvOp::ToSintAny | ConvOp::ToSint),
                to,
                arg,
            } = func.inst(inst)
            {
                // One that does not fit gives any number.
                if let (ConvOp::ToSintAny, Type::I32, Some(whole)) = (*op, *to, func.i64_source(*arg)) {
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
                InstData::Brif { cond, then, else_ } => {
                    let folded = if let Some(c) = const_of(func, *cond) {
                        Some(if c as u32 != 0 { then } else { else_ })
                    } else if let Some(&Some(t)) = facts.get(func.resolve(*cond).index()) {
                        Some(if t { then } else { else_ })
                    } else if then == else_ {
                        Some(then)
                    } else {
                        None
                    };
                    if let Some(dest) = folded {
                        let dest = dest.clone();
                        func.insts[inst.index()] = InstData::Jump { dest };
                        terminators_changed = true;
                    }
                    continue;
                }
                InstData::BrTable {
                    index,
                    targets,
                    default,
                } => {
                    if let Some(c) = const_of(func, *index).or_else(|| sets.single(func, *index)) {
                        let dest = targets.get(c as u32 as usize).unwrap_or(default).clone();
                        func.insts[inst.index()] = InstData::Jump { dest };
                        terminators_changed = true;
                    }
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
            let one_is_known = match *func.inst(inst) {
                InstData::IntCmp { args: [x, y], .. } => const_of(func, x).is_some() || const_of(func, y).is_some(),
                InstData::FloatCmp { .. } => true,
                _ => false,
            };
            if let Some(bits) = one_is_known.then(|| fold_int_float_compare(func, func.inst(inst))).flatten() {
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
            if let InstData::IntCmp { cc, args } = *func.inst(inst) {
                if let Some(truth) = sets.decide(func, cc, args) {
                    func.insts[inst.index()] = const_data(Type::I32, truth as u64);
                }
            }
            let data = func.inst(inst);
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
            } else if let Some(v) = identity(func, data) {
                func.replace_uses(result, func.resolve(v));
                removed.push(inst);
                continue;
            }
            if !args_const {
                reduce(func, inst, &mut constants);
            }
            if !func.inst(inst).is_pure() {
                continue;
            }

            if let Some(v) = key_of(func, func.inst(inst)).and_then(|key| table.get_or_insert(key, result, span)) {
                func.replace_uses(result, v);
                removed.push(inst);
            }
        }
        remove_in_order(&mut func.blocks[b.index()].insts, &removed);
        if b != func.entry() && fact_mark != fact_log.len() {
            stack.push(Step::Leave(fact_mark, set_mark));
        }
        for &c in children[b.index()].iter().rev() {
            stack.push(Step::Enter(c));
        }
    }
    constants.insert(func);
    // A use comes after what defines it here, and was given its operands as they are now.
    if func.layout.len() == cfg.rpo.len() {
        func.aliases_resolved();
    } else {
        func.resolve_aliases();
    }
    if !terminators_changed {
        *cfg_slot = Some(cfg);
    }
}

/// Pass on what is known of a condition where the branch `inst` passes the condition: nothing then has
/// to have it as a number.
fn carry_facts(func: &mut Function, inst: Inst, facts: &[Option<bool>], constants: &mut Constants) {
    let data = func.inst(inst);
    let tested = if let InstData::Brif { cond, .. } = data { Some(func.resolve(*cond)) } else { None };
    let is_known = |&a: &Value| {
        let v = func.resolve(a);
        tested == Some(v) || facts.get(v.index()).copied().flatten().is_some()
    };
    if tested.is_none() && facts.is_empty() || !data.successors().iter().any(|c| c.args.iter().any(is_known)) {
        return;
    }
    let mut data = func.inst(inst).clone();
    let mut changed = false;
    let mut pass = |func: &mut Function, to: &mut BlockCall, cond: Option<(Value, bool)>| {
        for a in &mut to.args {
            let v = func.resolve(*a);
            let known = match cond {
                Some((c, truth)) if c == v => Some(truth),
                _ => facts.get(v.index()).copied().flatten(),
            };
            let Some(truth) = known.filter(|&truth| func.value_type(v) == Type::I32 && (!truth || is_truth(func, v, 4))) else { continue };
            if const_of(func, v).is_none() {
                *a = constants.get(func, Type::I32, truth.into());
                changed = true;
            }
        }
    };
    match &mut data {
        InstData::Jump { dest } => pass(func, dest, None),
        InstData::Brif { cond, then, else_ } => {
            let cond = func.resolve(*cond);
            pass(func, then, Some((cond, true)));
            pass(func, else_, Some((cond, false)));
        }
        _ => {}
    }
    if changed {
        func.insts[inst.index()] = data;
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
    let mut record = |v: Value| {
        if facts.len() <= v.index() {
            facts.resize(func.values.len(), None);
        }
        let fact = &mut facts[v.index()];
        if fact.is_none() {
            *fact = Some(truth);
            log.push(v);
            sets.assume(func, v, truth);
        }
    };
    record(cond);
    if let ValueDef::Result(inst, 0) = func.values[cond.index()].def {
        if let InstData::Binary { op, args } = func.inst(inst) {
            if (*op == BinaryOp::Band && truth) || (*op == BinaryOp::Bor && !truth) {
                for &a in args {
                    record(func.resolve(a));
                }
            }
        }
    }
}

fn is_foldable_trapping(data: &InstData) -> bool {
    matches!(data, InstData::Binary { .. } | InstData::Convert { .. })
}

/// Remove overwritten private stores, unused pure instructions, unused
/// loads that cannot trap and unused block parameters.
pub fn dce(func: &mut Function) {
    dce_with(func, None);
}

/// [`dce`] with the graph, if there is one, which describes `func`.
fn dce_with(func: &mut Function, cfg: Option<&Cfg>) {
    let removable = |func: &Function, i: Inst| {
        func.inst(i).is_pure()
            || matches!(func.inst(i), InstData::Load { .. })
                && (func.mem_flags(i).notrap || func.mem_flags(i).stable)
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
    let edges = Edges::new(func, cfg);
    let mut dead_writes = Vec::new();
    for &b in &func.layout {
        let insts = &func.blocks[b.index()].insts;
        dead_writes.clear();
        for (at, &inst) in insts.iter().enumerate() {
            let d = func.inst(inst);
            if removable(func, inst) {
                continue;
            }
            if let InstData::Store { kind, addr, offset, .. } = *d {
                if func.mem_flags(inst).writeback
                    && memory::overwritten(func, &insts[at + 1..], kind, addr, offset)
                {
                    dead_writes.push(inst);
                    continue;
                }
            }
            // Effects and control flow: operands are live, except branch arguments, which
            // are live only through their parameter.
            match d {
                InstData::Jump { .. } => {}
                InstData::Brif { cond, .. } => mark(*cond, &mut live, &mut work),
                InstData::BrTable { index, .. } => mark(*index, &mut live, &mut work),
                _ => d.for_each_arg(|a| mark(a, &mut live, &mut work)),
            }
            // Side-effecting results are kept regardless.
        }
        remove_in_order(&mut func.blocks[b.index()].insts, &dead_writes);
    }
    let entry = func.entry();
    for &p in &func.blocks[entry.index()].params {
        mark(p, &mut live, &mut work);
    }
    while let Some(v) = work.pop() {
        match func.values[v.index()].def {
            ValueDef::Result(inst, _) => {
                func.inst(inst)
                    .for_each_arg(|a| mark(a, &mut live, &mut work));
            }
            ValueDef::Param(b, n) => {
                edges.each(func, b, |_, _, args| mark(args[n as usize], &mut live, &mut work));
            }
            ValueDef::Alias(to) => mark(to, &mut live, &mut work),
        }
    }
    let mut dead: Vec<bool> = Vec::new();
    let mut into: Vec<(Inst, u32)> = Vec::new();
    for bi in 0..func.layout.len() {
        let b = func.layout[bi];
        let insts = std::mem::take(&mut func.blocks[b.index()].insts);
        let mut insts = insts;
        insts.retain(|&i| !removable(func, i) || func.results(i).iter().any(|r| live[r.index()]));
        func.blocks[b.index()].insts = insts;
        if b == entry {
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
            edges.list(func, b, &mut into);
            remove_params(func, b, &dead, &into);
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

/// Give the ways from other code into cold blocks that pass something only cold code needs a
/// block of their own, for it to be made in.
fn split_cold_ways(func: &mut Function, cfg: &Cfg) -> bool {
    let cold = crate::cfg::slow_paths(func, cfg);
    if !cold.iter().any(|&c| c) {
        return false;
    }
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
                        let to = if cold[c.block.index()] { &mut passed } else { &mut wanted };
                        c.args.iter().for_each(|a| to[a.index()] = true);
                    }
                }
                d => d.for_each_arg(|a| wanted[a.index()] = true),
            }
        }
    }
    let moves = |func: &Function, v: Value| {
        passed[v.index()]
            && (!wanted[v.index()] || free[v.index()])
            && const_of(func, v).is_none()
            && matches!(func.values[v.index()].def, ValueDef::Result(i, 0) if func.inst(i).is_pure() && func.results(i).len() == 1)
    };
    let mut changed = false;
    for &b in cfg.rpo.iter().filter(|b| !cold[b.index()]) {
        let Some(t) = func.terminator(b).filter(|&t| matches!(func.inst(t), InstData::Brif { .. })) else { continue };
        for slot in 0..2 {
            let to = func.inst(t).successors()[slot].clone();
            if !cold[to.block.index()] || !to.args.iter().any(|&a| moves(func, a)) {
                continue;
            }
            let way = func.create_block();
            func.blocks[way.index()].cold = true;
            let jump = func.make_inst(InstData::Jump { dest: to });
            func.blocks[way.index()].insts.push(jump);
            func.layout.push(way);
            *func.insts[t.index()].successor_mut(slot) = BlockCall { block: way, args: ValueList::new() };
            changed = true;
        }
    }
    changed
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
    if split_cold_ways(func, &cfg) {
        cfg = Cfg::new(func);
    }
    sink_with(func, &cfg);
    *cfg_slot = Some(cfg);
}

fn sink_with(func: &mut Function, cfg: &Cfg) {
    let cold = crate::cfg::slow_paths(func, cfg);
    if !cold.iter().any(|&c| c) {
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
            let stays = at.iter().any(|&u| u == b || !cold[u.index()]);
            if at.is_empty() || (stays && !free[r.index()]) {
                continue;
            }
            targets.clear();
            for &u in at.iter().filter(|u| cold[u.index()]) {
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
