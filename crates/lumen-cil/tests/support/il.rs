//! Replace short method bodies in a copy of an SDK-built test assembly.
//! Keep the original PE layout, CLI headers, tokens and local signatures.

// Included by multiple integration crates, each using a subset.
#![allow(dead_code)]

use lumen_cil::metadata::{AsmId, Assembly};
use std::fs;
use std::path::{Path, PathBuf};

pub struct Fixture {
    pub asm: Assembly,
    pub image: Vec<u8>,
    dll: PathBuf,
}

impl Fixture {
    pub fn new(dll: &Path) -> Self {
        let image = fs::read(dll).unwrap();
        let asm = Assembly::load(AsmId(0), image.clone(), None).unwrap();
        Self { asm, image, dll: dll.to_owned() }
    }

    /// Resolve a unique method on a top-level test type in the global namespace.
    pub fn method(&self, ty: &str, name: &str) -> u32 {
        let owner = self.asm.find_type("", ty).unwrap();
        let mut methods = self.asm.type_methods(owner).filter(|&r| self.asm.method_name(r) == name);
        let rid = methods.next().unwrap_or_else(|| panic!("missing {ty}.{name}"));
        assert!(methods.next().is_none(), "overloaded {ty}.{name}");
        rid
    }

    pub fn token(&self, ty: &str, name: &str) -> [u8; 4] {
        (0x0600_0000 | self.method(ty, name)).to_le_bytes()
    }

    pub fn offset(&self, span: &[u8]) -> usize {
        span.as_ptr() as usize - self.asm.image().bytes().as_ptr() as usize
    }

    /// Replace a complete body without exception regions. Pad at entry so
    /// the last instruction remains terminal. CoreCLR rejects even unreachable
    /// trailing nops as falling off the end of a method. Moving the whole
    /// sequence together preserves relative branches and tail-call adjacency.
    pub fn replace(&mut self, ty: &str, name: &str, code: &[u8]) {
        let body = self.asm.method_body(self.method(ty, name)).unwrap().unwrap().code;
        assert!(code.len() <= body.len(), "insufficient space in {ty}.{name}");
        let start = self.offset(body);
        let dst = &mut self.image[start..start + body.len()];
        let (padding, instructions) = dst.split_at_mut(body.len() - code.len());
        padding.fill(0); // nop
        instructions.copy_from_slice(code);
    }

    /// Keep the manifest name. When a renamed DLL sits beside the SDK's
    /// original app.dll, CoreCLR can resolve the entry assembly to the
    /// unmodified file. Reserve a fresh directory even for simultaneous
    /// saves with the same label, with no sibling DLL or old deps.json.
    pub fn save(self, stem: &str) -> PathBuf {
        let base = self.dll.parent().expect("SDK output directory");
        let pid = std::process::id();
        let mut n = 0;
        let dir = loop {
            let path = base.join(format!("il-{stem}-{pid}-{n}"));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
                Err(e) => panic!("create {}: {e}", path.display()),
            }
        };
        let out = dir.join(format!("{}.dll", self.asm.name));
        let config = self.dll.with_extension("runtimeconfig.json");
        fs::copy(&config, out.with_extension("runtimeconfig.json"))
            .unwrap_or_else(|e| panic!("copy {} to {}: {e}", config.display(), dir.display()));
        fs::write(&out, self.image).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
        out
    }
}
