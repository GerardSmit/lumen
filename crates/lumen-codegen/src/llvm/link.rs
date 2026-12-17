//! Assemble independent, verified Lumen exports in a single LLVM context.
use super::{api::*, message, public_symbol, Module};
use std::ffi::CString;
use std::ptr;

impl Module {
    /// Materialize an immutable byte range with a native data relocation.
    /// Its explicit length excludes the extra sentinel byte. Embedded zero
    /// bytes are data. The provider may borrow only the requested range.
    pub fn byte_literal(&mut self, id: u32, bytes: &[u8]) -> Result<u32, String> {
        let len = u32::try_from(bytes.len()).map_err(|_| "native byte range exceeds u32")?;
        if len == u32::MAX { return Err("native byte literal cannot hold its sentinel".into()); }
        let symbol = format!("lumen_literal_{id}");
        self.import_data(id, &symbol, 1)?;
        let name = &self.contract.data[&id].0;
        // SAFETY: LLVM copies exactly len bytes, even with embedded NUL.
        // The global stays private to this module across independent links.
        unsafe {
            let init = (self.api.LLVMConstStringInContext)(self.context, bytes.as_ptr().cast(), len, 0);
            let slot = self.constant_global(name, init);
            (self.api.LLVMSetLinkage)(slot, 9); // LLVMPrivateLinkage
            if self.contract.elf {
                let section = CString::new(format!(".rodata.{symbol}")).unwrap();
                (self.api.LLVMSetSection)(slot, section.as_ptr());
            }
        }
        Ok(len)
    }

    /// One mutable slot per source module. Identical definitions in separate
    /// export units are coalesced at LLVM link time, before native codegen.
    pub fn numeric_slot(&mut self, module: u32, id: u32, initial: f64) -> Result<(), String> {
        self.numeric_binding(module, id, id, initial)
    }

    /// The local IR address index can differ from the binding ordinal when
    /// the current compilation includes multiple source modules.
    pub fn numeric_binding(&mut self, module: u32, slot: u32, id: u32, initial: f64) -> Result<(), String> {
        let symbol = format!("lumen_state_{module}_{slot}");
        self.import_data(id, &symbol, 8)?;
        let name = &self.contract.data[&id].0;
        let api = self.api;
        // SAFETY: the unique symbol and initializer belong to this context.
        unsafe {
            let bits = (api.LLVMIntTypeInContext)(self.context, 64);
            let value = (api.LLVMConstInt)(bits, initial.to_bits(), 0);
            let double = (api.LLVMDoubleTypeInContext)(self.context);
            let slot = (api.LLVMAddGlobal)(self.raw, double, name.as_ptr());
            (api.LLVMSetInitializer)(slot, (api.LLVMConstBitCast)(value, double));
            (api.LLVMSetAlignment)(slot, 8);
            (api.LLVMSetLinkage)(slot, 3); // LLVMLinkOnceODRLinkage
        }
        Ok(())
    }

    /// Keep module storage local to this object, even when the host links
    /// multiple programs compiled with the same module ordinals.
    pub fn seal_state(&mut self) {
        let api = self.api;
        // SAFETY: linkage changes preserve the list and the address type.
        unsafe {
            let mut item = (api.LLVMGetFirstGlobal)(self.raw);
            while item != Val::NULL {
                let mut size = 0;
                let p = (api.LLVMGetValueName2)(item, &mut size);
                if size > 0 && (api.LLVMGetLinkage)(item) == 3
                    && std::slice::from_raw_parts(p.cast::<u8>(), size).starts_with(b"lumen_state_")
                {
                    (api.LLVMSetLinkage)(item, 8); // LLVMInternalLinkage
                }
                item = (api.LLVMGetNextGlobal)(item);
            }
        }
    }

    /// Give a standalone definition its final public C name before linking.
    /// Preserve source-level names in DWARF. Put private callees in distinct
    /// sections too, including when several inputs have an identically named
    /// helper that is later removed by the linker.
    pub fn name_export(&mut self, old: &str, name: &str) -> Result<(), String> {
        let old = public_symbol(old)?;
        let symbol = public_symbol(name)?;
        let api = self.api;
        // SAFETY: all handles are owned by this module and names are copied.
        unsafe {
            let item = (api.LLVMGetNamedFunction)(self.raw, old.as_ptr());
            if item == Val::NULL || (api.LLVMIsDeclaration)(item) != 0 {
                return Err(format!("missing LLVM export {old:?}"));
            }
            if (old != symbol && (api.LLVMGetNamedFunction)(self.raw, symbol.as_ptr()) != Val::NULL)
                || (api.LLVMGetNamedGlobal)(self.raw, symbol.as_ptr()) != Val::NULL
            {
                return Err(format!("duplicate LLVM export {name}"));
            }
            (api.LLVMSetValueName2)(item, symbol.as_ptr(), name.len());
            if self.contract.elf {
                let mut next = 0;
                let mut f = (api.LLVMGetFirstFunction)(self.raw);
                while f != Val::NULL {
                    if (api.LLVMIsDeclaration)(f) == 0 {
                        let section = if f == item {
                            format!(".text.{name}")
                        } else {
                            next += 1;
                            format!(".text.{name}.local.{next}")
                        };
                        let section = CString::new(section).unwrap();
                        (api.LLVMSetSection)(f, section.as_ptr());
                    }
                    f = (api.LLVMGetNextFunction)(f);
                }
            }
        }
        Ok(())
    }

    /// The direct service requirements remaining after optimization. Code
    /// generation can still add target-specific builtins and math libcalls.
    pub fn imports(&self) -> Vec<String> {
        let mut names = Vec::new();
        // SAFETY: iteration is read-only and names are copied immediately.
        unsafe {
            let mut f = (self.api.LLVMGetFirstFunction)(self.raw);
            while f != Val::NULL {
                if (self.api.LLVMIsDeclaration)(f) != 0 {
                    let mut len = 0;
                    let p = (self.api.LLVMGetValueName2)(f, &mut len);
                    if len > 0 {
                        let name = std::slice::from_raw_parts(p.cast::<u8>(), len);
                        if !name.starts_with(b"llvm.") {
                            names.push(String::from_utf8_lossy(name).into_owned());
                        }
                    }
                }
                f = (self.api.LLVMGetNextFunction)(f);
            }
        }
        names.sort();
        names
    }

    /// Join completed exports, never untrusted user-supplied bitcode.
    /// A link failure invalidates this module. Link after adding definitions.
    pub fn link_export(&mut self, source: Self) -> Result<(), String> {
        if self.target() != source.target() {
            return Err("cannot link different LLVM targets".into());
        }
        let bytes = source.bitcode()?;
        let api = self.api;
        // SAFETY: the reader gets a copy of verified bitcode from the same
        // LLVM library. LLVMLinkModules2 consumes the parsed module even on
        // error. The source module retains its original private context.
        unsafe {
            let buffer = (api.LLVMCreateMemoryBufferWithMemoryRangeCopy)(
                bytes.as_ptr().cast(), bytes.len(), c"export".as_ptr(),
            );
            let mut unit = Mod::NULL;
            let mut diagnostic = ptr::null_mut();
            let failed = (api.LLVMParseBitcodeInContext)(self.context, buffer, &mut unit, &mut diagnostic);
            (api.LLVMDisposeMemoryBuffer)(buffer);
            if failed != 0 {
                return Err(message(api, diagnostic));
            }
            for name in source.functions().into_iter().chain(source.imports()) {
                let key = CString::new(name.as_str()).map_err(|_| "invalid LLVM symbol")?;
                let dest = (api.LLVMGetNamedFunction)(self.raw, key.as_ptr());
                let src = (api.LLVMGetNamedFunction)(unit, key.as_ptr());
                if (api.LLVMGetNamedGlobal)(self.raw, key.as_ptr()) != Val::NULL ||
                    (dest != Val::NULL && (src == Val::NULL || (api.LLVMIsDeclaration)(dest) == 0
                        || (api.LLVMIsDeclaration)(src) == 0
                        || (api.LLVMGlobalGetValueType)(src) != (api.LLVMGlobalGetValueType)(dest)))
                {
                    (api.LLVMDisposeModule)(unit);
                    return Err(format!("conflicting LLVM symbol {name}"));
                }
            }
            if (api.LLVMLinkModules2)(self.raw, unit) != 0 {
                return Err("failed to link LLVM exports".into());
            }
        }
        self.verify()
    }
}
