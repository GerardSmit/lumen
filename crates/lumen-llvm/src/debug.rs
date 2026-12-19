//! DWARF line tables for a freestanding ELF. No variable descriptions,
//! host VM layout or runtime symbol lookup is required by the guest.
use super::{api::*, Module};
use std::ffi::CStr;

impl Module {
    /// Select the source of subsequent definitions. One file per definition,
    /// so LLVM can retain the original callee and call-site chain when inlining.
    pub fn line_tables(&mut self, file: &str) -> Result<(), String> {
        if file.is_empty() || file.contains('\0') {
            return Err("invalid LLVM source file".into());
        }
        if self.source.is_none() {
            let api = self.api;
            // SAFETY: all constants and metadata are in this module's context.
            unsafe {
                let int = (api.LLVMIntTypeInContext)(self.context, 32);
                let flag = |name: &CStr, value: u32| {
                    let constant = (api.LLVMConstInt)(int, value.into(), 0);
                    (api.LLVMAddModuleFlag)(self.raw, 1, name.as_ptr(), name.to_bytes().len(),
                        (api.LLVMValueAsMetadata)(constant));
                };
                flag(c"Debug Info Version", (api.LLVMDebugMetadataVersion)());
                flag(c"Dwarf Version", 4);
            }
        }
        self.source = Some(file.to_owned());
        Ok(())
    }

    /// Change file at a definition boundary without enabling debug output
    /// on a module that didn't request it.
    pub fn select_source(&mut self, path: &str) -> Result<(), String> {
        if self.source.is_some() { self.line_tables(path)?; }
        Ok(())
    }

    pub(super) unsafe fn debug_scope(
        &self, fun: Val, symbol: &CStr, local: bool, first: u32,
    ) -> Metadata {
        let Some(path) = self.source.as_deref() else { return Metadata::NULL };
        if first == 0 {
            return Metadata::NULL;
        }
        let api = self.api;
        let b = (api.LLVMCreateDIBuilder)(self.raw);
        let (dir, filename) = path.rsplit_once(['/', '\\']).unwrap_or((".", path));
        let file = (api.LLVMDIBuilderCreateFile)(
            b, filename.as_ptr().cast(), filename.len(), dir.as_ptr().cast(), dir.len(),
        );
        let empty = c"".as_ptr();
        // LLVM's C-ABI language identifier, line tables only, no split DWARF.
        (api.LLVMDIBuilderCreateCompileUnit)(
            b, 1, file, c"Lumen".as_ptr(), 5, 1, empty, 0, 0, empty, 0, 2, 0, 0, 0, empty, 0, empty, 0,
        );
        let sig = (api.LLVMDIBuilderCreateSubroutineType)(b, file, std::ptr::null_mut(), 0, 0);
        let len = symbol.to_bytes().len();
        let scope = (api.LLVMDIBuilderCreateFunction)(
            b, file, symbol.as_ptr(), len, symbol.as_ptr(), len, file, first,
            sig, local.into(), 1, first, 0, 1,
        );
        (api.LLVMSetSubprogram)(fun, scope);
        (api.LLVMDIBuilderFinalize)(b);
        (api.LLVMDisposeDIBuilder)(b);
        scope
    }
}
