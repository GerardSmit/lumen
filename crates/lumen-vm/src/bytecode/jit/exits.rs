//! Per-thread diagnostics for `LUMEN_VM_JIT_LOG=exits`. Inlined code reports the instruction
//! that gave up, which need not be the instruction the interpreter resumes at.
use super::profile::{Home, HomeOf};
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Counts {
    functions: BTreeMap<usize, Function>,
}

struct Function {
    // Keep distinct anonymous functions apart, even when their prototypes have gone.
    _home: Arc<Home>,
    name: Arc<str>,
    sites: BTreeMap<(u32, &'static str), u64>,
}

impl Counts {
    pub(super) fn note(&mut self, home: &Arc<Home>, name: impl FnOnce() -> Arc<str>, pc: u32, what: &'static str) {
        let f = self.functions.entry(Arc::as_ptr(home) as usize).or_insert_with(|| Function {
            _home: home.clone(),
            name: name(),
            sites: BTreeMap::new(),
        });
        *f.sites.entry((pc, what)).or_default() += 1;
    }

    pub(super) fn helper<L: Lang>(&mut self, p: &Proto<L>, pc: usize, what: &'static str) {
        let home = &p.jit.home.get_or_init(HomeOf::default).0;
        self.note(home, || p.label().into(), pc as u32, what);
    }

    pub(super) fn left<L: Lang>(&mut self, p: &Proto<L>, pc: usize, kind: u64) {
        let what = match kind {
            EXIT_RESUME => "resume",
            EXIT_ENTRY_FAIL => "entry",
            EXIT_SKIP => "skip",
            EXIT_POLL => "poll",
            EXIT_YIELD | EXIT_SUSPEND => "suspend",
            EXIT_THROW => "throw",
            _ => return,
        };
        self.helper(p, pc, what);
    }
}

impl Drop for Counts {
    fn drop(&mut self) {
        for (id, f) in self.functions.values().enumerate() {
            for (&(pc, what), n) in &f.sites {
                log(format_args!("exits {n} {what} #{id} {}@{pc}", f.name));
            }
        }
    }
}

#[test]
fn exit_counts_separate_helpers_and_functions_with_the_same_name() {
    let mut counts = Counts::default();
    let a = Arc::new(Home::default());
    let b = Arc::new(Home::default());
    for (f, what) in [(&a, "guard"), (&a, "native"), (&a, "guard"), (&b, "guard")] {
        counts.note(f, || "f".into(), 5, what);
    }
    let first = &counts.functions[&(Arc::as_ptr(&a) as usize)];
    assert_eq!(counts.functions.len(), 2);
    assert_eq!(first.sites[&(5, "guard")], 2);
    assert_eq!(first.sites[&(5, "native")], 1);
}
