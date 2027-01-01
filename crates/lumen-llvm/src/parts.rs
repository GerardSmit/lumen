//! Compile a large module as several parts, on several threads.
//!
//! A context belongs to one thread, so each part is read back into its own from the bitcode of the whole
//! module, which is read lazily: only the bodies a part needs are ever built there. What the parts are follows
//! from the module alone. The number of threads changes how long it takes, and nothing in the result.
use super::{api::*, merge, parse, Module, Optimization, Output, TargetSpec};
use lumen_os::parallel;
#[cfg(feature = "stream-macho")]
pub(super) mod stream;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{c_void, CString};

/// Instructions that fill a part. A module that does not fill more than one is compiled as a whole.
pub(super) const PART: usize = 40_000;
/// The most parts that are filled: those of a larger module get larger. One more takes what is left over,
/// and with it a set of parts has to fit [`Seen`].
const MOST: usize = 48;
/// The most instructions of a private function that each part which calls it gets a copy of its own of.
const COPIED: usize = 32;
/// The most instructions of a private function that other parts get to see, to inline it.
const SHOWN: usize = 400;

/// A set of parts.
type Seen = u64;
const ALL: Seen = Seen::MAX;

/// LLVMLinkage and LLVMVisibility.
const EXTERNAL: u32 = 0;
const AVAILABLE_EXTERNALLY: u32 = 1;
const INTERNAL: u32 = 8;
const PRIVATE: u32 = 9;
const HIDDEN: u32 = 1;

/// Where the definitions of a module go.
pub(super) struct Plan {
    items: Vec<Item>,
    /// The instructions of each part.
    weights: Vec<usize>,
}

/// One function or variable with a definition.
struct Item {
    name: CString,
    function: bool,
    /// Nothing outside the module can name it.
    private: bool,
    reach: Reach,
    owner: usize,
    /// The parts that can refer to it.
    seen: Seen,
}

/// What a part gets of a definition that another part owns.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// A copy, under the same private name.
    Copy,
    /// The definition, to inline or read, and never to emit.
    Show,
    /// The declaration.
    Declare,
}

#[derive(Debug, PartialEq, Eq)]
enum Role { Keep, Publish, Show, Declare }

impl Item {
    fn elsewhere(&self) -> bool { self.seen & !(1 << self.owner) != 0 }

    fn role(&self, part: usize) -> Role {
        match self.reach {
            Reach::Copy => Role::Keep,
            _ if self.owner == part => if self.private && self.elsewhere() { Role::Publish } else { Role::Keep },
            Reach::Show => Role::Show,
            Reach::Declare => Role::Declare,
        }
    }

    /// Whether parts find each other's definition by a name that must not leave the program.
    fn published(&self) -> bool { self.private && self.reach != Reach::Copy && self.elsewhere() }
}

/// Call `found` for every use of `value`, with the function it is in and whether it is a call of the value.
/// There is no function around a use by the initial value of a variable.
///
/// # Safety
/// `value` is alive, and `found` changes no uses.
pub(super) unsafe fn uses(api: &Api, value: Val, found: &mut dyn FnMut(Option<Val>, bool)) {
    let mut at = (api.LLVMGetFirstUse)(value);
    while at != Use::NULL {
        let user = (api.LLVMGetUser)(at);
        if (api.LLVMIsAInstruction)(user) != Val::NULL {
            let f = (api.LLVMGetBasicBlockParent)((api.LLVMGetInstructionParent)(user));
            // The callee is the last operand of a call.
            let called = (api.LLVMIsACallInst)(user) != Val::NULL
                && (api.LLVMGetOperandUse)(user, (api.LLVMGetNumOperands)(user) as u32 - 1) == at;
            found(Some(f), called);
        } else if (api.LLVMIsAGlobalValue)(user) != Val::NULL {
            found(None, false);
        } else {
            uses(api, user, &mut |f, _| found(f, false));
        }
        at = (api.LLVMGetNextUse)(at);
    }
}

/// The groups that `join` makes of the numbers below its length, by their first member.
struct Groups(Vec<usize>);

impl Groups {
    fn of(&mut self, mut n: usize) -> usize {
        while self.0[n] != n {
            self.0[n] = self.0[self.0[n]];
            n = self.0[n];
        }
        n
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.of(a), self.of(b));
        self.0[a.max(b)] = a.min(b);
    }
}

/// Fill parts with groups of these weights, in their order. A group that fills a part has one to itself.
/// Returns the part of each group and the weight of each part.
fn fill(groups: &[usize], part: usize) -> (Vec<usize>, Vec<usize>) {
    let full = part.max(groups.iter().sum::<usize>().div_ceil(MOST)).max(1);
    let mut weights = Vec::new();
    let mut open = None;
    let places = groups.iter().map(|&weight| {
        let at = match open {
            Some(at) if weight < full => at,
            _ => {
                weights.push(0);
                weights.len() - 1
            }
        };
        weights[at] += weight;
        if weight < full { open = (weights[at] < full).then_some(at); }
        at
    }).collect();
    (places, weights)
}

/// How a module was set up for its target: triple, CPU and features.
struct Aim(Option<(String, String, String)>);

impl Aim {
    fn of(m: &Module) -> Self {
        let text = |s: &CString| s.to_string_lossy().into_owned();
        Self(m.target().map(|triple| {
            let (cpu, features) = m.tuning.as_ref().map(|t| (text(&t.cpu), text(&t.features))).unwrap_or_default();
            (triple, cpu, features)
        }))
    }

    fn set(&self, m: &mut Module) -> Result<(), String> {
        let Some((triple, cpu, features)) = &self.0 else { return Ok(()) };
        m.set_target_spec(TargetSpec { triple, cpu, features })
    }
}

/// Verified bitcode and target settings shared by the workers. Only the
/// byte slice crosses threads. The source module is gone before they start.
struct Snapshot {
    bits: Output,
    aim: Aim,
    level: Optimization,
    threads: usize,
}

#[cfg(feature = "parallel-macho")]
pub(super) type Linker<'a> = Box<dyn FnOnce(&[Vec<u8>]) -> Result<Vec<u8>, String> + 'a>;

/// An external linker must localize hidden names shared between the
/// parts, so two compiled programs can coexist in one executable.
#[cfg(feature = "parallel-macho")]
fn linked_object(plan: &Plan, first: &[u8], bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    validate_object(first, bytes, plan.items.iter().filter(|i| i.published()).map(|i| &i.name),
        plan.items.iter().filter(|i| !i.private).map(|i| &i.name))
}

#[cfg(feature = "parallel-macho")]
fn validate_object<'a>(first: &[u8], bytes: Vec<u8>, private: impl Iterator<Item = &'a CString>,
    exports: impl Iterator<Item = &'a CString>) -> Result<Vec<u8>, String> {
    use object::{BinaryFormat, Object, ObjectKind, ObjectSymbol};
    use std::collections::HashSet;
    let input = object::File::parse(first).map_err(|e| e.to_string())?;
    let file = object::File::parse(bytes.as_slice()).map_err(|e| e.to_string())?;
    if file.format() != BinaryFormat::MachO || file.kind() != ObjectKind::Relocatable
        || file.architecture() != input.architecture()
    {
        return Err("linker returned an incompatible Mach-O object".into());
    }
    // Darwin prefixes C symbols with '_'. A leading byte 1 in an LLVM
    // name requests its exact spelling in the object.
    let name = |item: &CString| {
        let bytes = item.as_bytes();
        match bytes.strip_prefix(&[1]) {
            Some(raw) => raw.to_vec(),
            None => [b"_".as_slice(), bytes].concat(),
        }
    };
    let private: HashSet<_> = private.map(name).collect();
    let mut exports: HashSet<_> = exports.map(name).collect();
    for symbol in file.symbols().filter(|s| s.is_global()) {
        let key = symbol.name_bytes().map_err(|e| e.to_string())?;
        if private.contains(key) {
            return Err(format!("linker exposed private symbol {}", String::from_utf8_lossy(key)));
        }
        if symbol.is_definition() { exports.remove(key); }
    }
    if !exports.is_empty() { return Err("linker omitted a Mach-O export".into()); }
    Ok(bytes)
}

impl Snapshot {
    fn new(module: Module, level: Optimization, threads: Option<usize>) -> Self {
        // SAFETY: a query without arguments.
        let shared = unsafe { (module.api.LLVMIsMultithreaded)() != 0 };
        let threads = if shared { threads.unwrap_or_else(parallel::threads) } else { 1 };
        Self { bits: module.bitcode_verified(), aim: Aim::of(&module), level, threads }
    }

    /// Optimize the parts and link them into one module again.
    fn join(self, plan: &Plan) -> Result<Module, String> {
        let parts = self.each_part(plan, |m| {
            let bits = m.bitcode_verified();
            drop(m);
            Ok(bits.bytes().to_vec())
        })?;
        drop(self.bits);
        let mut out = Module::new("lumen")?;
        let api = out.api;
        for bits in parts {
            // SAFETY: linking consumes the eagerly parsed module, even when it fails.
            unsafe {
                let unit = parse(api, out.context, &bits)?;
                drop(bits);
                if (api.LLVMLinkModules2)(out.raw, unit) != 0 { return Err("failed to link the parts of an LLVM module".into()); }
            }
        }
        for item in plan.items.iter().filter(|i| i.published()) {
            // SAFETY: the name is terminated and the handles belong to this module. A private linkage also
            // takes back the visibility.
            unsafe {
                let value = out.named(item, out.raw);
                if value == Val::NULL { continue; }
                if (api.LLVMIsDeclaration)(value) != 0 { return Err(format!("no part defines {:?}", item.name)); }
                (api.LLVMSetLinkage)(value, INTERNAL);
            }
        }
        out.set_level(self.level)?;
        self.aim.set(&mut out)?;
        out.verify()?;
        Ok(out)
    }

    /// What `finish` makes of every optimized part, in their order.
    fn each_part(
        &self, plan: &Plan, finish: impl Fn(Module) -> Result<Vec<u8>, String> + Sync,
    ) -> Result<Vec<Vec<u8>>, String> {
        let (bits, aim, level) = (self.bits.bytes(), &self.aim, self.level);
        let report = std::env::var_os("LUMEN_OPT_STATS").is_some();
        parallel::on(self.threads, 0..plan.weights.len(), |&part| plan.weights[part], |part| -> Result<Vec<u8>, String> {
            let start = std::time::Instant::now();
            let mut m = Module::part(bits, plan, part)?;
            m.set_level(level)?;
            aim.set(&mut m)?;
            m.optimize(level)?;
            let optimized = start.elapsed().as_millis();
            let out = finish(m)?;
            if report {
                eprintln!("[native] part {part}: {} instructions, optimized in {optimized} ms, emitted {} bytes in {} ms",
                    plan.weights[part], out.len(), start.elapsed().as_millis() - optimized);
            }
            Ok(out)
        }).into_iter().collect()
    }
}

impl Module {
    /// Optimize, and emit a relocatable object for the selected target or else the host. A large module is
    /// compiled in parts by `threads` threads (as many as the machine has, up to a limit, when None).
    pub fn compile(self, level: Optimization, threads: Option<usize>) -> Result<Vec<u8>, String> {
        self.compile_by(PART, level, threads)
    }

    /// Like [`Self::compile`], allowing a host linker to combine Mach-O objects
    /// for a divided macOS module. The linker receives one object per part, in
    /// order, and should return a relocatable object with hidden names localized.
    /// On failure LLVM joins the bitcode and emits one object instead.
    #[cfg(feature = "parallel-macho")]
    pub fn compile_with_linker(
        self, level: Optimization, threads: Option<usize>,
        link: impl FnOnce(&[Vec<u8>]) -> Result<Vec<u8>, String>,
    ) -> Result<Vec<u8>, String> {
        self.compile_parts(PART, level, threads, Some(Box::new(link)))
    }

    pub(super) fn compile_by(self, part: usize, level: Optimization, threads: Option<usize>) -> Result<Vec<u8>, String> {
        self.compile_parts(part, level, threads, #[cfg(feature = "parallel-macho")] None)
    }

    pub(super) fn compile_parts(
        mut self, part: usize, level: Optimization, threads: Option<usize>,
        #[cfg(feature = "parallel-macho")] link: Option<Linker<'_>>,
    ) -> Result<Vec<u8>, String> {
        self.set_level(level)?;
        if self.machine == Machine::NULL {
            self.set_target(&self.target().unwrap_or_else(|| self.host_triple()))?;
        }
        let Some(plan) = self.plan(part, level, true)? else {
            self.optimize_verified(level)?;
            return self.object_verified();
        };
        let triple = self.target().unwrap_or_default();
        let snapshot = Snapshot::new(self, level, threads);
        if !merge::supports(&triple) {
            #[cfg(feature = "parallel-macho")]
            if let Some(link) = link.filter(|_| triple.contains("-apple-darwin") || triple.contains("-apple-macos")) {
                let objects = snapshot.each_part(&plan, Module::object_verified)?;
                match link(&objects).and_then(|bytes| linked_object(&plan, &objects[0], bytes)) {
                    Ok(bytes) => return Ok(bytes),
                    Err(why) if std::env::var_os("LUMEN_OPT_STATS").is_some() =>
                        eprintln!("[native] cannot combine Mach-O objects ({why}), joining bitcode"),
                    Err(_) => {}
                }
            }
            return snapshot.join(&plan)?.object_verified();
        }
        let objects = snapshot.each_part(&plan, Module::object_verified)?;
        drop(snapshot);
        let private: BTreeSet<&[u8]> = plan.items.iter().filter(|i| i.published()).map(|i| i.name.as_bytes()).collect();
        merge::objects(&objects, |name| private.contains(name))
    }

    /// [`Self::optimize`], where a large module is optimized in parts, as [`Self::compile`] does.
    pub fn optimize_parts(self, level: Optimization, threads: Option<usize>) -> Result<Self, String> {
        self.optimize_by(PART, level, threads)
    }

    pub(super) fn optimize_by(mut self, part: usize, level: Optimization, threads: Option<usize>) -> Result<Self, String> {
        match self.plan(part, level, false)? {
            Some(plan) => Snapshot::new(self, level, threads).join(&plan),
            None => {
                self.optimize_verified(level)?;
                Ok(self)
            }
        }
    }

    /// The module with only what `part` has of the one in `bits`.
    fn part(bits: &[u8], plan: &Plan, part: usize) -> Result<Self, String> {
        let out = Self::new("lumen")?;
        let api = out.api;
        // SAFETY: the bytes outlive the lazily read module, which linking consumes. All handles belong to it.
        unsafe {
            let buffer = (api.LLVMCreateMemoryBufferWithMemoryRange)(bits.as_ptr().cast(), bits.len(), c"part".as_ptr(), 0);
            let mut unit = Mod::NULL;
            if (api.LLVMGetBitcodeModuleInContext2)(out.context, buffer, &mut unit) != 0 {
                (api.LLVMDisposeMemoryBuffer)(buffer);
                return Err("cannot read the bitcode of an LLVM module back".into());
            }
            let mut attributes = Vec::new();
            for item in &plan.items {
                let role = item.role(part);
                if role == Role::Keep { continue; }
                let value = out.named(item, unit);
                if value == Val::NULL {
                    (api.LLVMDisposeModule)(unit);
                    return Err(format!("{:?} is missing in the bitcode of its LLVM module", item.name));
                }
                match role {
                    Role::Keep => unreachable!(),
                    Role::Publish => (api.LLVMSetLinkage)(value, EXTERNAL),
                    Role::Show => (api.LLVMSetLinkage)(value, AVAILABLE_EXTERNALLY),
                    Role::Declare if item.function => {
                        out.declare_only(unit, value, item, &mut attributes);
                        continue;
                    }
                    Role::Declare => {
                        (api.LLVMSetLinkage)(value, EXTERNAL);
                        (api.LLVMSetInitializer)(value, Val::NULL);
                    }
                }
                if item.private { (api.LLVMSetVisibility)(value, HIDDEN); } else { (api.LLVMSetDLLStorageClass)(value, 0); }
            }
            // This builds the bodies of what the part owns and of the private functions those need.
            if (api.LLVMLinkModules2)(out.raw, unit) != 0 { return Err("failed to take a part of an LLVM module".into()); }
        }
        Ok(out)
    }

    /// Put a declaration in the place of a function that has a body.
    unsafe fn declare_only(&self, unit: Mod, f: Val, item: &Item, attributes: &mut Vec<Attr>) {
        let api = self.api;
        let new = (api.LLVMAddFunction)(unit, c"".as_ptr(), (api.LLVMGlobalGetValueType)(f));
        (api.LLVMSetFunctionCallConv)(new, (api.LLVMGetFunctionCallConv)(f));
        // Those of the function itself, of the result and of the parameters.
        for at in std::iter::once(u32::MAX).chain(0..=(api.LLVMCountParams)(f)) {
            let count = (api.LLVMGetAttributeCountAtIndex)(f, at) as usize;
            if count == 0 { continue; }
            attributes.resize(count, Attr::NULL);
            (api.LLVMGetAttributesAtIndex)(f, at, attributes.as_mut_ptr());
            for &attribute in attributes.iter() { (api.LLVMAddAttributeAtIndex)(new, at, attribute); }
        }
        if item.private { (api.LLVMSetVisibility)(new, HIDDEN); }
        (api.LLVMReplaceAllUsesWith)(f, new);
        (api.LLVMDeleteFunction)(f);
        (api.LLVMSetValueName2)(new, item.name.as_ptr(), item.name.as_bytes().len());
    }

    unsafe fn named(&self, item: &Item, unit: Mod) -> Val {
        if item.function { (self.api.LLVMGetNamedFunction)(unit, item.name.as_ptr()) }
        else { (self.api.LLVMGetNamedGlobal)(unit, item.name.as_ptr()) }
    }

    /// Divide the module in parts of about `part` instructions. None when it is not worth that, or when it has
    /// something that cannot be divided.
    fn plan(&mut self, part: usize, level: Optimization, object: bool) -> Result<Option<Plan>, String> {
        self.verify()?;
        // With neither optimization nor machine code to emit, workers
        // would only serialize and re-link an unchanged module.
        let work = object || level != Optimization::None;
        let report = std::env::var_os("LUMEN_OPT_STATS").is_some();
        if !work && !report { return Ok(None); }
        // A freestanding image is collected by section, and line tables name their module.
        if self.contract.elf || self.source.is_some() { return Ok(None); }
        let api = self.api;
        // SAFETY: the module is verified, and nothing is added or removed while its lists are walked.
        unsafe {
            if (api.LLVMGetFirstGlobalAlias)(self.raw) != Val::NULL || (api.LLVMGetFirstGlobalIFunc)(self.raw) != Val::NULL {
                return Ok(None);
            }
            let functions = self.definitions();
            let mut variables = Vec::new();
            let mut v = (api.LLVMGetFirstGlobal)(self.raw);
            while v != Val::NULL {
                if (api.LLVMIsDeclaration)(v) == 0 { variables.push(v); }
                v = (api.LLVMGetNextGlobal)(v);
            }
            let divisible = |&v: &Val| matches!((api.LLVMGetLinkage)(v), EXTERNAL | INTERNAL | PRIVATE);
            let split = work && functions.len() > 1 && functions.iter().chain(&variables).all(divisible);
            if !split && !report { return Ok(None); }
            let weights: Vec<usize> = functions.iter().map(|&f| self.instructions(f)).collect();
            let total = weights.iter().sum::<usize>();
            if report {
                let mut largest = weights.clone();
                largest.sort_unstable_by(|a, b| b.cmp(a));
                largest.truncate(8);
                let linkages: BTreeSet<_> = functions.iter().chain(&variables).filter(|v| !divisible(v))
                    .map(|&v| (api.LLVMGetLinkage)(v)).collect();
                eprintln!("[native] {total} instructions, largest {largest:?}, linkages {linkages:?}");
            }
            if !split || total <= part { return Ok(None); }

            let used: Vec<Used> = {
                let index = functions.iter().enumerate().map(|(n, f)| (f.0, n)).collect();
                let mut last = vec![usize::MAX; functions.len()];
                functions.iter().chain(&variables).enumerate()
                    .map(|(n, &v)| Used::of(api, v, &index, n, &mut last)).collect()
            };
            let keep = self.kind("noinline");
            let private = |v: Val| (api.LLVMGetLinkage)(v) != EXTERNAL;
            let inlined = |n: usize| private(functions[n]) && !self.marked(functions[n], keep);

            // What only one function calls is best inlined there, whatever its size.
            let mut groups = Groups((0..functions.len()).collect());
            for (n, used) in used[..functions.len()].iter().enumerate() {
                if let (true, true, &[caller]) = (inlined(n), used.called_only, &used.by[..]) { groups.join(n, caller); }
            }
            let mut order: Vec<usize> = Vec::new();
            let mut heavy = vec![0; functions.len()];
            for (n, weight) in weights.iter().enumerate() {
                let group = groups.of(n);
                if group == n { order.push(n); }
                heavy[group] += weight;
            }
            let (places, weights_of_parts) = fill(&order.iter().map(|&g| heavy[g]).collect::<Vec<_>>(), part);
            if places.iter().all(|&p| p == places[0]) { return Ok(None); }
            let mut place = vec![0; functions.len()];
            for (&group, &at) in order.iter().zip(&places) { place[group] = at; }

            let reach = |n: usize| match weights[n] {
                0..=COPIED if private(functions[n]) && used[n].called_only => Reach::Copy,
                0..=SHOWN if inlined(n) => Reach::Show,
                _ => Reach::Declare,
            };
            let reaches: Vec<Reach> = (0..functions.len()).map(reach).collect();
            let owners: Vec<usize> = (0..functions.len()).map(|n| place[groups.of(n)]).collect();
            let seen = spread(&used, &owners, &reaches);

            if level != Optimization::None {
                // A caller in another part no longer sees what a function does not do.
                self.run_passes(c"cgscc(function-attrs)")?;
                self.verify()?;
            }
            let mut items = Vec::with_capacity(functions.len() + variables.len());
            for (n, &value) in functions.iter().chain(&variables).enumerate() {
                let function = n < functions.len();
                let reach = match function {
                    true => reaches[n],
                    false if (api.LLVMIsGlobalConstant)(value) != 0 => Reach::Show,
                    false => Reach::Declare,
                };
                let first = if seen[n] == 0 { 0 } else { seen[n].trailing_zeros() as usize };
                let owner = if function { owners[n] } else { first };
                items.push(Item { name: self.name_of(value)?, function, private: private(value), reach, owner, seen: seen[n] });
            }
            Ok(Some(Plan { items, weights: weights_of_parts }))
        }
    }

    unsafe fn instructions(&self, f: Val) -> usize {
        let api = self.api;
        let mut count = 0;
        let mut block = (api.LLVMGetFirstBasicBlock)(f);
        while block != Bb::NULL {
            let mut i = (api.LLVMGetFirstInstruction)(block);
            while i != Val::NULL {
                count += 1;
                i = (api.LLVMGetNextInstruction)(i);
            }
            block = (api.LLVMGetNextBasicBlock)(block);
        }
        count
    }

    /// The name of a definition, which gets one if it had none: parts know it by that.
    unsafe fn name_of(&self, value: Val) -> Result<CString, String> {
        let api = self.api;
        let mut len = 0;
        let mut text = (api.LLVMGetValueName2)(value, &mut len);
        if len == 0 {
            // LLVM adds a number when the name is taken.
            (api.LLVMSetValueName2)(value, c"lumen_part".as_ptr(), 10);
            text = (api.LLVMGetValueName2)(value, &mut len);
        }
        CString::new(std::slice::from_raw_parts(text.cast::<u8>(), len)).map_err(|_| "NUL in LLVM symbol".into())
    }
}

/// What refers to a definition.
struct Used {
    /// The functions that do, by number, each once.
    by: Vec<usize>,
    /// Something outside every function does.
    always: bool,
    /// Every use is a call of it.
    called_only: bool,
}

impl Used {
    unsafe fn of(api: &Api, value: Val, index: &HashMap<*mut c_void, usize>, item: usize, last: &mut [usize]) -> Self {
        let (mut by, mut always, mut called_only) = (Vec::new(), false, true);
        uses(api, value, &mut |f, called| {
            called_only &= called;
            match f.and_then(|f| index.get(&f.0)) {
                // Multiple calls by one function give one edge, regardless
                // of where they occur in LLVM's use list.
                Some(&n) => if std::mem::replace(&mut last[n], item) != item { by.push(n); },
                None => always = true,
            }
        });
        Self { by, always, called_only }
    }
}

/// The parts that can refer to each definition: a function is in the part that owns it, and in every part that
/// can refer to it when those get its body. `used` starts with the functions.
fn spread(used: &[Used], owners: &[usize], reaches: &[Reach]) -> Vec<Seen> {
    // Every caller's own part needs its direct dependencies. Only copies
    // and bodies available for inlining carry those needs to other parts.
    let mut needs = vec![Vec::new(); owners.len()];
    let mut seen = Vec::with_capacity(used.len());
    for (n, u) in used.iter().enumerate() {
        let mut direct = if u.always { ALL } else { 0 };
        for &f in &u.by {
            direct |= 1 << owners[f];
            if reaches[f] != Reach::Declare { needs[f].push(n); }
        }
        seen.push(direct);
    }
    // A long backwards chain should take one walk, not one whole graph
    // pass per edge. A queued function propagates all newly reached parts.
    let mut queued = vec![false; owners.len()];
    let mut work = Vec::new();
    for f in 0..owners.len() {
        if !needs[f].is_empty() && seen[f] & !(1 << owners[f]) != 0 {
            queued[f] = true;
            work.push(f);
        }
    }
    while let Some(f) = work.pop() {
        queued[f] = false;
        for &n in &needs[f] {
            let extra = seen[f] & !seen[n];
            if extra == 0 { continue; }
            seen[n] |= extra;
            if n < owners.len() && !needs[n].is_empty() && !queued[n] && extra & !(1 << owners[n]) != 0 {
                queued[n] = true;
                work.push(n);
            }
        }
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(by: &[usize]) -> Used { Used { by: by.to_vec(), always: false, called_only: true } }

    #[test]
    fn parts_are_filled_in_order_and_fit_a_set() {
        assert_eq!(fill(&[4, 4, 4, 4], 8), (vec![0, 0, 1, 1], vec![8, 8]));
        // A group that fills a part does not end the one that is being filled.
        assert_eq!(fill(&[3, 20, 3, 3, 1], 8), (vec![0, 1, 0, 0, 2], vec![9, 20, 1]));
        assert_eq!(fill(&[1], 8), (vec![0], vec![1]));
        for sizes in [vec![1usize; 10_000], vec![9; 1000], (0..5000).map(|n| n % 37).collect()] {
            let (places, weights) = fill(&sizes, 8);
            assert!(weights.len() < Seen::BITS as usize, "{}", weights.len());
            assert_eq!(weights.iter().sum::<usize>(), sizes.iter().sum::<usize>());
            assert!(places.iter().all(|&p| p < weights.len()));
        }
    }

    #[test]
    fn groups_keep_their_first_member() {
        let mut groups = Groups((0..6).collect());
        groups.join(4, 2);
        groups.join(2, 1);
        groups.join(1, 4);
        assert_eq!((0..6).map(|n| groups.of(n)).collect::<Vec<_>>(), [0, 1, 1, 3, 1, 5]);
    }

    #[test]
    fn a_body_that_other_parts_see_shows_them_what_it_calls() {
        // 0 calls 1, which calls 2, which calls 3. Each is owned by the part of its number.
        let chain = [used(&[]), used(&[0]), used(&[1]), used(&[2])];
        let owners = [0, 1, 2, 3];
        use Reach::*;
        assert_eq!(spread(&chain, &owners, &[Declare; 4]), [0, 0b1, 0b10, 0b100]);
        assert_eq!(spread(&chain, &owners, &[Declare, Show, Copy, Declare]), [0, 0b1, 0b11, 0b111]);
        // Calls in a circle, and a use that is in no function.
        let circle = [used(&[1]), Used { by: vec![0], always: true, called_only: false }];
        assert_eq!(spread(&circle, &[0, 1], &[Show, Show]), [ALL, ALL]);
    }

    #[test]
    fn reverse_dependencies_reach_variables_and_stop_at_declarations() {
        let mut chain: Vec<_> = (1..=1024).map(|f| used(&[f])).collect();
        chain.push(Used { by: Vec::new(), always: true, called_only: false });
        chain.push(used(&[0])); // A variable referenced only by the last callee.
        let owners = vec![2; 1025];
        let mut reach = vec![Reach::Show; owners.len()];
        assert_eq!(spread(&chain, &owners, &reach), vec![ALL; chain.len()]);
        reach[512] = Reach::Declare;
        let seen = spread(&chain, &owners, &reach);
        assert!(seen[..512].iter().all(|&s| s == 0b100));
        assert!(seen[512..1025].iter().all(|&s| s == ALL));
        assert_eq!(seen[1025], 0b100);
    }

    #[test]
    fn only_what_another_part_uses_is_published() {
        let item = |private, reach, seen| Item { name: c"f".into(), function: true, private, reach, owner: 1, seen };
        assert_eq!(item(true, Reach::Declare, 0b10).role(1), Role::Keep);
        assert_eq!(item(true, Reach::Declare, 0b11).role(1), Role::Publish);
        assert_eq!(item(true, Reach::Declare, 0b11).role(0), Role::Declare);
        assert_eq!(item(true, Reach::Show, 0b11).role(0), Role::Show);
        assert_eq!(item(true, Reach::Copy, 0b11).role(0), Role::Keep);
        assert_eq!(item(false, Reach::Declare, 0b11).role(1), Role::Keep);
        assert!(item(true, Reach::Show, 0b11).published());
        assert!(!item(true, Reach::Copy, 0b11).published() && !item(false, Reach::Declare, 0b11).published());
        assert!(!item(true, Reach::Declare, 0b10).published());
    }
}
