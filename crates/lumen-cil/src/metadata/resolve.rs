//! Assembly resolution: finding the file behind an `AssemblyRef`, and the type behind a
//! `TypeRef` (through type forwarders and nesting).
//!
//! Search order for an assembly name: assemblies already loaded, the application directory, then
//! the installed shared framework (`<dotnet>/shared/Microsoft.NETCore.App/<version>/`), where the
//! version comes from the application's `*.runtimeconfig.json` (the highest installed version
//! with the same major, else the highest installed).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cildec::{PeImage, TableId, Token};

use super::assembly::{AsmId, Assembly, Result};

pub const FRAMEWORK: &str = "Microsoft.NETCore.App";

/// A type definition somewhere in the loaded assemblies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DefRef {
    pub asm: AsmId,
    pub rid: u32,
}

pub(crate) enum ImageLoadError {
    Invalid,
    Conflict(String),
}

#[derive(Default)]
pub struct Universe {
    assemblies: Vec<Rc<Assembly>>,
    by_name: HashMap<String, AsmId>,
    // Scope 0 is the default binder. Scope IDs are local to a single
    // runtime and are never reused, including after an explicit Unload.
    scopes: HashMap<AsmId, usize>,
    search: Vec<PathBuf>,
    missing: HashMap<String, ()>,
    type_refs: HashMap<(AsmId, u32), DefRef>,
    content_hashes: HashMap<AsmId, u64>,
    closure_hashes: RefCell<HashMap<AsmId, Option<u64>>>,
}

impl Universe {
    pub fn new() -> Universe {
        Universe::default()
    }

    pub fn add_search_dir(&mut self, dir: PathBuf) {
        if !self.search.contains(&dir) {
            self.search.push(dir);
        }
    }

    /// Add the application directory of `main` and the shared framework directory it runs on.
    pub fn configure_for(&mut self, main: &Path) {
        if let Some(dir) = main.parent() {
            self.add_search_dir(dir.to_path_buf());
        }
        if let Some(fw) = crate::corelib::framework::locate(main) {
            self.add_search_dir(fw);
        }
    }

    pub fn get(&self, id: AsmId) -> &Rc<Assembly> {
        &self.assemblies[id.0 as usize]
    }

    pub fn assemblies(&self) -> &[Rc<Assembly>] {
        &self.assemblies
    }

    pub fn load_file(&mut self, path: &Path) -> Result<AsmId> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.load_bytes(bytes, Some(path.to_path_buf()))
    }

    pub fn load_bytes(&mut self, bytes: Vec<u8>, path: Option<PathBuf>) -> Result<AsmId> {
        let id = AsmId(self.assemblies.len() as u32);
        let asm = Assembly::load(id, bytes, path)?;
        if let Some(&existing) = self.by_name.get(&asm.name) {
            return Ok(existing);
        }
        self.by_name.insert(asm.name.clone(), id);
        self.assemblies.push(Rc::new(asm));
        self.closure_hashes.get_mut().clear();
        Ok(id)
    }

    pub(crate) fn scope_of(&self, id: AsmId) -> usize {
        self.scopes.get(&id).copied().unwrap_or(0)
    }

    pub(crate) fn loaded_in(&self, scope: usize, name: &str) -> Option<AsmId> {
        self.assemblies.iter().find(|a| self.scope_of(a.id) == scope && a.name.eq_ignore_ascii_case(name)).map(|a| a.id)
    }

    /// Bind an explicit managed load without publishing a private image in
    /// the default search path. Reject bad images and conflicting identities
    /// before promoting the PE storage to the metadata lifetime.
    pub(crate) fn load_in_context(
        &mut self,
        scope: usize,
        bytes: Vec<u8>,
        path: Option<PathBuf>,
    ) -> std::result::Result<AsmId, ImageLoadError> {
        use ImageLoadError::{Conflict, Invalid};
        let image = PeImage::parse(&bytes).map_err(|_| Invalid)?;
        let md = image.metadata().map_err(|_| Invalid)?;
        let row = md.tables().row::<cildec::tables::AssemblyRow>(1).map_err(|_| Invalid)?;
        let name = md.strings().str(row.name).map_err(|_| Invalid)?;
        if name.is_empty() {
            return Err(Invalid);
        }
        if let Some(existing) = self.loaded_in(scope, name) {
            if self.get(existing).image().bytes() == bytes.as_slice() {
                return Ok(existing);
            }
            return Err(Conflict(name.to_owned()));
        }
        if scope != 0 && name.eq_ignore_ascii_case(crate::corelib::framework::CORELIB) {
            return Err(Conflict(name.to_owned()));
        }
        let id = AsmId(self.assemblies.len() as u32);
        let shared = self.assemblies.iter().find(|a| a.name.eq_ignore_ascii_case(name) && a.image().bytes() == bytes.as_slice());
        let asm = match shared {
            Some(existing) => Assembly::from_image(id, existing.image().bytes(), path),
            None => Assembly::load(id, bytes, path),
        }.map_err(|_| Invalid)?;
        if scope == 0 {
            self.missing.remove(&asm.name);
            self.by_name.insert(asm.name.clone(), id);
            self.closure_hashes.get_mut().clear();
        } else {
            self.scopes.insert(id, scope);
        }
        self.assemblies.push(Rc::new(asm));
        Ok(id)
    }

    /// Records the hash of the bytes of `asm`, which an image uses to tell assemblies apart.
    pub fn set_content_hash(&mut self, asm: AsmId, hash: u64) {
        self.content_hashes.insert(asm, hash);
        self.closure_hashes.get_mut().clear();
    }

    /// A stable hash of `asm` and every loaded assembly its references reach, the core library always among them: the sorted
    /// (name, content hash) pairs, a reference without an assembly of its own counting as hash 0. `None` when
    /// one of the loaded assemblies has no content hash.
    pub fn closure_hash(&self, asm: AsmId) -> Option<u64> {
        // The serialized image key only contains simple names and hashes.
        // A private binding can resolve those names to different statics.
        if self.scopes.contains_key(&asm) {
            return None;
        }
        if let Some(&h) = self.closure_hashes.borrow().get(&asm) {
            return h;
        }
        let h = self.compute_closure_hash(asm);
        self.closure_hashes.borrow_mut().insert(asm, h);
        h
    }

    fn compute_closure_hash(&self, asm: AsmId) -> Option<u64> {
        // Code depends on the core library even when its assembly only names facades of it.
        let core = self.by_name.get(crate::corelib::framework::CORELIB).copied();
        let mut work: Vec<AsmId> = core.into_iter().filter(|&c| c != asm).chain([asm]).collect();
        let mut seen: HashSet<AsmId> = work.iter().copied().collect();
        let mut pairs: Vec<(&str, u64)> = Vec::new();
        while let Some(id) = work.pop() {
            let a = self.assemblies.get(id.0 as usize)?;
            pairs.push((&a.name, *self.content_hashes.get(&id)?));
            let mut rid = 1;
            while let Some(name) = a.assembly_ref_name(rid) {
                rid += 1;
                // Not a name that only stands for the core library: those appear as code asks for them.
                match self.by_name.get(name).filter(|t| self.get(**t).name == *name) {
                    Some(&t) => {
                        if seen.insert(t) {
                            work.push(t);
                        }
                    }
                    None => pairs.push((name, 0)),
                }
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        let mut h = lumen_common::fasthash::FNV1A64_OFFSET;
        for (name, hash) in pairs {
            h = lumen_common::fasthash::fnv1a64(h, name.as_bytes());
            h = lumen_common::fasthash::fnv1a64(h, &[0]);
            h = lumen_common::fasthash::fnv1a64(h, &hash.to_le_bytes());
        }
        Some(h)
    }

    /// The assembly called `name`, loading it from the search path when needed.
    pub fn assembly_named(&mut self, name: &str) -> Option<AsmId> {
        if let Some(&id) = self.by_name.get(name) {
            return Some(id);
        }
        if self.missing.contains_key(name) {
            return None;
        }
        let file = format!("{name}.dll");
        let found = self.search.iter().map(|d| d.join(&file)).find(|p| p.is_file());
        let loaded = found.and_then(|p| self.load_file(&p).ok());
        let loaded = loaded.or_else(|| {
            let facade = name != crate::corelib::framework::CORELIB && (name.starts_with("System.") || name == "netstandard" || name == "mscorlib");
            facade.then(|| self.assembly_named(crate::corelib::framework::CORELIB)).flatten()
        });
        match loaded {
            Some(id) => {
                self.by_name.insert(name.to_string(), id);
                self.closure_hashes.get_mut().clear();
                Some(id)
            }
            None => {
                self.missing.insert(name.to_string(), ());
                None
            }
        }
    }

    /// The assembly an `AssemblyRef` row of `from` names.
    pub fn assembly_ref(&mut self, from: AsmId, rid: u32) -> Option<AsmId> {
        let name = self.get(from).assembly_ref_name(rid)?;
        self.assembly_from(from, name)
    }

    /// String type references in metadata use the declaring assembly's
    /// load scope, just like AssemblyRef rows.
    pub(crate) fn assembly_from(&mut self, from: AsmId, name: &str) -> Option<AsmId> {
        if let Some(&scope) = self.scopes.get(&from) {
            if let Some(id) = self.loaded_in(scope, name) {
                return Some(id);
            }
        }
        self.assembly_named(name)
    }

    /// The definition a `TypeDef` or `TypeRef` token of `from` names.
    pub fn resolve_type(&mut self, from: AsmId, token: Token) -> Option<DefRef> {
        match token.table()? {
            TableId::TypeDef => Some(DefRef { asm: from, rid: token.rid() }),
            TableId::TypeRef => {
                if let Some(&d) = self.type_refs.get(&(from, token.rid())) {
                    return Some(d);
                }
                let d = self.resolve_type_ref(from, token)?;
                self.type_refs.insert((from, token.rid()), d);
                Some(d)
            }
            _ => None,
        }
    }

    fn resolve_type_ref(&mut self, from: AsmId, token: Token) -> Option<DefRef> {
        let asm = self.get(from).clone();
        let info = asm.type_ref(token.rid()).ok()?;
        match info.scope.table()? {
            TableId::AssemblyRef => {
                let target = self.assembly_ref(from, info.scope.rid())?;
                self.find_in(target, info.namespace, info.name)
            }
            TableId::TypeRef => {
                let outer = self.resolve_type(from, info.scope)?;
                let oa = self.get(outer.asm).clone();
                oa.nested_type(outer.rid, info.name).map(|rid| DefRef { asm: outer.asm, rid })
            }
            _ => self.find_in(from, info.namespace, info.name),
        }
    }

    /// `namespace.name` in assembly `asm`, following type forwarders.
    pub fn find_in(&mut self, asm: AsmId, namespace: &str, name: &str) -> Option<DefRef> {
        self.find_exact(asm, namespace, name).or_else(|| self.find_in_corelib(asm, namespace, name))
    }

    /// A qualified name may only use the selected image or a forwarder.
    /// Bound a chain by the number of loaded images, including modules
    /// loaded during this walk, so a forwarding cycle cannot recurse.
    pub(crate) fn find_exact(&mut self, mut asm: AsmId, namespace: &str, name: &str) -> Option<DefRef> {
        let mut steps = 0;
        while steps < self.assemblies.len() {
            let a = self.get(asm);
            if let Some(rid) = a.find_type(namespace, name) {
                return Some(DefRef { asm, rid });
            }
            let fwd = a.forwarder(namespace, name)?;
            if fwd.table()? != TableId::AssemblyRef {
                return None;
            }
            asm = self.assembly_ref(asm, fwd.rid())?;
            steps += 1;
        }
        None
    }

    /// The type in `System.Private.CoreLib` when a reference assembly or facade (`System.Runtime`,
    /// `netstandard`, or one whose forwarders ILLink removed) does not hold or forward it.
    fn find_in_corelib(&mut self, from: AsmId, namespace: &str, name: &str) -> Option<DefRef> {
        let core = self.assembly_named(crate::corelib::framework::CORELIB)?;
        if core == from {
            return None;
        }
        let rid = self.get(core).find_type(namespace, name)?;
        Some(DefRef { asm: core, rid })
    }
}

/// The directory of the shared framework `main` runs on.
pub fn framework_dir(main: &Path) -> Option<PathBuf> {
    let root = dotnet_root()?;
    let base = root.join("shared").join(FRAMEWORK);
    let wanted = runtime_config_version(main);
    let mut versions: Vec<(Vec<u32>, PathBuf)> = std::fs::read_dir(&base)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (parse_version(&e.file_name().to_string_lossy()), e.path()))
        .filter(|(v, _)| v.first().is_some_and(|&major| major >= MIN_FRAMEWORK_MAJOR))
        .collect();
    versions.sort();
    if let Some(w) = wanted {
        let major = w.first().copied();
        if let Some((_, p)) = versions.iter().rev().find(|(v, _)| v.first().copied() == major) {
            return Some(p.clone());
        }
    }
    versions.pop().map(|(_, p)| p)
}

/// The oldest shared framework the runtime can run on: it follows .NET 11's CoreLib (delegates
/// unified into `Delegate` with a `Wrapper[]` invocation list, among others).
pub const MIN_FRAMEWORK_MAJOR: u32 = 11;

fn parse_version(s: &str) -> Vec<u32> {
    s.split(['.', '-']).map(|p| p.parse().unwrap_or(0)).collect()
}

fn dotnet_root() -> Option<PathBuf> {
    if let Some(r) = std::env::var_os("DOTNET_ROOT") {
        return Some(PathBuf::from(r));
    }
    let candidates: &[&str] = if cfg!(windows) {
        &["C:/Program Files/dotnet"]
    } else {
        &["/usr/share/dotnet", "/usr/lib/dotnet", "/usr/local/share/dotnet", "/opt/dotnet"]
    };
    candidates.iter().map(PathBuf::from).find(|p| p.is_dir())
}

/// The framework version the application's `runtimeconfig.json` asks for.
fn runtime_config_version(main: &Path) -> Option<Vec<u32>> {
    let cfg = main.with_extension("runtimeconfig.json");
    let text = std::fs::read_to_string(cfg).ok()?;
    let at = text.find("\"version\"")?;
    let rest = &text[at + 9..];
    let start = rest.find('"')? + 1;
    let end = rest[start..].find('"')?;
    Some(parse_version(&rest[start..start + end]))
}
