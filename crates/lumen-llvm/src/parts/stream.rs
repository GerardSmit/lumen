//! Close groups of independent non-inlinable bodies before the next group
//! is built. Keep only the ABI, declarations and constants in the root.
use super::*;
use crate::{lower, Function};
use std::mem::swap;

const GROUP: usize = 96_000;
const IN_FLIGHT: usize = 1_000_000;

#[derive(Default)]
pub struct BodyStream {
    open: Option<Module>,
    weight: usize,
    chunks: Vec<(usize, Vec<u8>)>,
    shared: BTreeSet<(CString, bool)>,
}

impl BodyStream {
    /// Define a private callback with no extra frame argument. Its callers
    /// always use the declared ABI, even across a forward reference.
    pub fn define(&mut self, root: &mut Module, id: u32, f: Function, pointers: &[usize]) -> Result<(), String> {
        let size: usize = f.layout.iter().map(|b| f.blocks[b.index()].insts.len()).sum();
        if self.weight != 0 && self.weight + size > GROUP { self.flush()?; }
        if self.open.is_none() {
            let mut m = Module::new("bodies")?;
            Aim::of(root).set(&mut m)?;
            #[cfg(feature = "loop-simd")]
            if root.loop_vectors() { m.enable_loop_simd(); }
            self.open = Some(m);
        }
        let m = self.open.as_mut().unwrap();
        root.expect_local(id, &f.sig, pointers)?;
        if !root.declared.remove(&id) { return Err(format!("duplicate LLVM local id {id}")); }
        let symbol = CString::new(format!("lumen_local_{id}")).unwrap();
        let abi = root.locals[&id].1.clone();
        let declare = |key: u32, name: CString, shared: &mut BTreeSet<(CString, bool)>| {
            let Some((sig, abi)) = root.locals.get(&key) else { return };
            // SAFETY: the name is terminated and the module owns the declaration.
            unsafe {
                if (m.api.LLVMGetNamedFunction)(m.raw, name.as_ptr()) == Val::NULL {
                    lower::declare(m, &name, sig, abi);
                }
            }
            shared.insert((name, true));
        };
        for ext in &f.funcs {
            if root.locals.contains_key(&ext.id) {
                declare(ext.id, CString::new(format!("lumen_local_{}", ext.id)).unwrap(), &mut self.shared);
            }
        }
        for inst in &f.insts {
            if let lumen_codegen::InstData::SymbolAddr { id } = inst {
                if let Some((key, name)) = root.contract.callbacks.get(id) {
                    declare(*key, name.clone(), &mut self.shared);
                }
                if let Some((name, _)) = root.contract.data.get(id) {
                    self.shared.insert((name.clone(), false));
                }
            }
        }
        // Only Rust signatures and import descriptions cross contexts.
        // Preserve the single module-wide word calling convention.
        swap(&mut root.contract, &mut m.contract);
        swap(&mut root.locals, &mut m.locals);
        swap(&mut root.words, &mut m.words);
        let result = lower::define(m, symbol.clone(), f, &abi, 0, Some(true));
        swap(&mut root.words, &mut m.words);
        swap(&mut root.locals, &mut m.locals);
        swap(&mut root.contract, &mut m.contract);
        result?;
        // SAFETY: define just installed this private function in m.
        unsafe {
            let fun = (m.api.LLVMGetNamedFunction)(m.raw, symbol.as_ptr());
            (m.api.LLVMSetLinkage)(fun, EXTERNAL);
            (m.api.LLVMSetVisibility)(fun, HIDDEN);
            self.weight += m.instructions(fun);
        }
        self.shared.insert((symbol, true));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if let Some(m) = self.open.take() {
            self.chunks.push((std::mem::take(&mut self.weight), m.bitcode()?));
        }
        Ok(())
    }

    fn publish(&self, root: &Module) -> Result<Vec<(CString, bool)>, String> {
        let api = root.api;
        let mut names = Vec::new();
        // SAFETY: all handles are looked up in the root, never in closed groups.
        unsafe {
            for (name, function) in &self.shared {
                let v = if *function { (api.LLVMGetNamedFunction)(root.raw, name.as_ptr()) }
                    else { (api.LLVMGetNamedGlobal)(root.raw, name.as_ptr()) };
                if v == Val::NULL { return Err(format!("missing root symbol {name:?}")); }
                if (api.LLVMIsDeclaration)(v) != 0 {
                    if !function { continue; }
                } else if matches!((api.LLVMGetLinkage)(v), PRIVATE | INTERNAL) {
                    (api.LLVMSetLinkage)(v, EXTERNAL);
                } else { continue; }
                (api.LLVMSetVisibility)(v, HIDDEN);
                names.push((name.clone(), *function));
            }
        }
        Ok(names)
    }

    /// Reassemble if the caller needs bitcode or native linking failed.
    pub fn join(mut self, root: &mut Module) -> Result<(), String> {
        self.flush()?;
        let names = self.publish(root)?;
        self.reassemble(root, names)
    }

    fn reassemble(self, root: &mut Module, names: Vec<(CString, bool)>) -> Result<(), String> {
        let api = root.api;
        // SAFETY: each link consumes its input. Look up all handles anew
        // after linking, since LLVM may replace any declaration.
        unsafe {
            for (_, bytes) in self.chunks {
                let m = parse(api, root.context, &bytes)?;
                if (api.LLVMLinkModules2)(root.raw, m) != 0 { return Err("cannot join streamed bodies".into()); }
            }
            for (name, function) in names {
                let v = if function { (api.LLVMGetNamedFunction)(root.raw, name.as_ptr()) }
                    else { (api.LLVMGetNamedGlobal)(root.raw, name.as_ptr()) };
                if v == Val::NULL || (api.LLVMIsDeclaration)(v) != 0 { return Err(format!("missing definition {name:?}")); }
                (api.LLVMSetLinkage)(v, INTERNAL);
            }
        }
        root.verify()
    }

    /// Emit independently in private LLVM contexts. Only bytes cross threads.
    pub fn compile(mut self, root: Module, level: Optimization, threads: Option<usize>,
        link: impl FnOnce(&[Vec<u8>]) -> Result<Vec<u8>, String>) -> Result<Vec<u8>, String> {
        self.flush()?;
        if self.chunks.is_empty() { return root.compile_with_linker(level, threads, link); }
        let names = self.publish(&root)?;
        let aim = Aim::of(&root);
        let api = root.api;
        let mut exports = Vec::new();
        // SAFETY: root is complete and no definitions change during this walk.
        let weight = unsafe {
            let mut count = 0;
            for f in root.definitions() {
                count += root.instructions(f);
                if (api.LLVMGetLinkage)(f) == EXTERNAL {
                    let name = root.name_of(f)?;
                    if !self.shared.contains(&(name.clone(), true)) { exports.push(name); }
                }
            }
            count
        };
        self.chunks.push((weight, root.bitcode()?));
        drop(root);
        let report = std::env::var_os("LUMEN_OPT_STATS").is_some();
        let chunks = &self.chunks;
        // SAFETY: a query without arguments.
        let workers = if unsafe { (api.LLVMIsMultithreaded)() } != 0 { threads.unwrap_or_else(parallel::threads) } else { 1 };
        let budget = Budget::new(chunks.iter().map(|(size, _)| *size));
        let mut jobs = parallel::on(workers, 0..chunks.len(), |_| 1, |_| -> Result<(usize, Vec<u8>), String> {
            let reservation = budget.acquire();
            let i = reservation.index;
            let (weight, bits) = &chunks[i];
            let start = std::time::Instant::now();
            let mut m = Module::from_bitcode(bits)?;
            m.set_level(level)?;
            aim.set(&mut m)?;
            m.optimize_verified(level)?;
            let optimized = start.elapsed().as_millis();
            let out = m.object_verified()?;
            if report {
                eprintln!("[native] part {i}: {weight} instructions, optimized in {optimized} ms, emitted {} bytes in {} ms",
                    out.len(), start.elapsed().as_millis() - optimized);
            }
            Ok((i, out))
        }).into_iter().collect::<Result<Vec<_>, _>>()?;
        // Completion order must not affect layout, even with one worker.
        jobs.sort_unstable_by_key(|(index, _)| *index);
        let parts: Vec<_> = jobs.into_iter().map(|(_, bytes)| bytes).collect();
        let result = link(&parts).and_then(|bytes| validate_object(&parts[0], bytes,
            names.iter().map(|(n, _)| n), exports.iter()));
        if let Ok(bytes) = result { return Ok(bytes); }
        if report { eprintln!("[native] streaming link failed: {result:?}"); }
        drop(parts);
        let mut root = Module::from_bitcode(&self.chunks.pop().unwrap().1)?;
        aim.set(&mut root)?;
        self.reassemble(&mut root, names)?;
        root.optimize(level)?;
        root.object_verified()
    }
}

/// Keep the largest group that fits running. Reserving in strict size
/// order would leave idle workers behind another large group.
struct Budget {
    state: std::sync::Mutex<(usize, BTreeSet<(usize, usize)>)>,
    ready: std::sync::Condvar,
}

struct Reservation<'a> {
    budget: &'a Budget,
    index: usize,
    size: usize,
}

impl Budget {
    fn new(weights: impl Iterator<Item = usize>) -> Self {
        // A single oversized function must still make progress.
        let pending = weights.enumerate().map(|(i, size)| (size.min(IN_FLIGHT), i)).collect();
        Self { state: std::sync::Mutex::new((IN_FLIGHT, pending)), ready: Default::default() }
    }

    fn acquire(&self) -> Reservation<'_> {
        let mut state = self.state.lock().unwrap();
        loop {
            let (free, pending) = &mut *state;
            if let Some(&(size, index)) = pending.range(..=(*free, usize::MAX)).next_back() {
                pending.remove(&(size, index));
                *free -= size;
                return Reservation { budget: self, index, size };
            }
            state = self.ready.wait(state).unwrap();
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.budget.state.lock().unwrap().0 += self.size;
        self.budget.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::{FunctionBuilder, MemKind, Signature, Type};

    #[test]
    fn separate_groups_resolve_forward_calls_callbacks_and_private_data() {
        let Some(mut root) = crate::tests::module() else { return };
        let mut stream = BodyStream::default();
        let sig = Signature::new(vec![], vec![Type::I64]);
        root.expect_local(2, &sig, &[]).unwrap();
        let mut f = Function::new("caller", sig.clone());
        let target = f.import_function(sig.clone(), 2);
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let value = b.call_fn(target, &[])[0];
        b.ret(&[value]);
        b.finish();
        stream.define(&mut root, 1, f, &[]).unwrap();
        root.callback(42, 1, &sig, &[]).unwrap();
        stream.flush().unwrap();

        root.byte_literal(4, &17u64.to_ne_bytes()).unwrap();
        let mut f = Function::new("reader", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let at = b.symbol_addr(4);
        let value = b.load(MemKind::I64, at, 0);
        b.ret(&[value]);
        b.finish();
        stream.define(&mut root, 2, f, &[]).unwrap();
        stream.flush().unwrap();

        let mut f = Function::new("address", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let at = b.symbol_addr(42);
        b.ret(&[at]);
        b.finish();
        stream.define(&mut root, 3, f, &[]).unwrap();
        let mut f = Function::new("entry", sig.clone());
        let target = f.import_function(sig, 3);
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let at = b.call_fn(target, &[])[0];
        b.ret(&[at]);
        b.finish();
        root.define("entry", &f).unwrap();
        stream.join(&mut root).unwrap();
        assert_eq!(root.functions(), ["entry"]);
        let jit = root.jit().unwrap();
        // SAFETY: both definitions take no arguments and return an i64.
        unsafe {
            let entry: extern "C" fn() -> u64 = std::mem::transmute(jit.address("entry").unwrap());
            let caller: extern "C" fn() -> u64 = std::mem::transmute(entry() as usize);
            assert_eq!(caller(), 17);
        }
    }

    #[test]
    fn single_heavy_body_can_consume_the_whole_budget_and_release_it() {
        let b = Budget::new([IN_FLIGHT + 1, IN_FLIGHT - 3, 5, 2].into_iter());
        let guard = b.acquire();
        assert_eq!(guard.index, 0);
        assert_eq!(b.state.lock().unwrap().0, 0);
        drop(guard);
        let large = b.acquire();
        let small = b.acquire();
        assert_eq!((large.index, small.index), (1, 3));
        drop((large, small));
        assert_eq!(b.acquire().index, 2);
        assert_eq!(b.state.lock().unwrap().0, IN_FLIGHT);
    }

    #[test]
    fn native_link_failure_reassembles_closed_groups() {
        let Some(mut root) = crate::tests::module() else { return };
        root.set_target("arm64-apple-darwin").unwrap();
        let mut stream = BodyStream::default();
        let sig = Signature::new(vec![], vec![Type::I64]);
        let mut f = Function::new("answer", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let value = b.iconst(Type::I64, 42);
        b.ret(&[value]);
        b.finish();
        stream.define(&mut root, 4, f, &[]).unwrap();
        let mut f = Function::new("entry", sig.clone());
        let target = f.import_function(sig, 4);
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let value = b.call_fn(target, &[])[0];
        b.ret(&[value]);
        b.finish();
        root.define("entry", &f).unwrap();
        let bytes = stream.compile(root, Optimization::Speed, Some(2), |parts| {
            assert_eq!(parts.len(), 2);
            Err("linker unavailable".into())
        }).unwrap();
        use object::{Object, ObjectSymbol};
        let file = object::File::parse(bytes.as_slice()).unwrap();
        let names: Vec<_> = file.symbols().filter(|s| s.is_global() && s.is_definition()).map(|s| s.name().unwrap()).collect();
        assert_eq!(names, ["_entry"]);
    }
}
