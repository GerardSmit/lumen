//! Assembly resolution: finding the file behind an `AssemblyRef`, and the type behind a
//! `TypeRef` (through type forwarders and nesting).
//!
//! Search order for an assembly name: assemblies already loaded, the application directory, then
//! the installed shared framework (`<dotnet>/shared/Microsoft.NETCore.App/<version>/`), where the
//! version comes from the application's `*.runtimeconfig.json` (the highest installed version
//! with the same major, else the highest installed).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cildec::{TableId, Token};

use super::assembly::{AsmId, Assembly, Result};

pub const FRAMEWORK: &str = "Microsoft.NETCore.App";

/// A type definition somewhere in the loaded assemblies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DefRef {
    pub asm: AsmId,
    pub rid: u32,
}

#[derive(Default)]
pub struct Universe {
    assemblies: Vec<Rc<Assembly>>,
    by_name: HashMap<String, AsmId>,
    search: Vec<PathBuf>,
    missing: HashMap<String, ()>,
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
        Ok(id)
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
        self.assembly_named(name)
    }

    /// The definition a `TypeDef` or `TypeRef` token of `from` names.
    pub fn resolve_type(&mut self, from: AsmId, token: Token) -> Option<DefRef> {
        match token.table()? {
            TableId::TypeDef => Some(DefRef { asm: from, rid: token.rid() }),
            TableId::TypeRef => {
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
            _ => None,
        }
    }

    /// `namespace.name` in assembly `asm`, following type forwarders.
    pub fn find_in(&mut self, asm: AsmId, namespace: &str, name: &str) -> Option<DefRef> {
        let a = self.get(asm).clone();
        if let Some(rid) = a.find_type(namespace, name) {
            return Some(DefRef { asm, rid });
        }
        let forwarded = a.forwarder(namespace, name).and_then(|fwd| match fwd.table()? {
            TableId::AssemblyRef => {
                let target = self.assembly_ref(asm, fwd.rid())?;
                (target != asm).then(|| self.find_in(target, namespace, name)).flatten()
            }
            _ => None,
        });
        forwarded.or_else(|| self.find_in_corelib(asm, namespace, name))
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
