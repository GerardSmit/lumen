//! A C start function for the dependency order selected by a frontend.
//! Guard storage is private. Programs with only constant initializers
//! require no startup service or writable guard.
use super::{api::*, public_symbol, Module};
use std::ffi::CString;

impl Module {
    /// Each body has signature `uint32_t(void *)`. The boolean selects
    /// retry after failure. Lazy initialization belongs at first access
    /// and must not be added to this list.
    pub fn define_start(&mut self, name: &str, ordered: &[(String, bool)]) -> Result<(), String> {
        self.start(name, ordered, None)
    }

    fn start(&mut self, name: &str, ordered: &[(String, bool)], shared: Option<&str>) -> Result<(), String> {
        let symbol = public_symbol(name)?;
        let shared = shared.map(public_symbol).transpose()?;
        let api = self.api;
        let anon = c"".as_ptr();
        // SAFETY: bodies and symbols are checked before any builder calls.
        // Every type, block and constant belongs to the same module context.
        unsafe {
            let word = (api.LLVMIntTypeInContext)(self.context, 32);
            let wide = (api.LLVMIntTypeInContext)(self.context, 64);
            let ptr = (api.LLVMPointerTypeInContext)(self.context, 0);
            let signature = |args: &mut [Ty]| (api.LLVMFunctionType)(word, args.as_mut_ptr(), args.len() as u32, 0);
            let expected = signature(&mut [ptr]);
            let guard_ty = signature(&mut [ptr, word, ptr, ptr]);
            let mut list = Vec::new();
            for (body, retry) in ordered {
                let key = public_symbol(body)?;
                let f = (api.LLVMGetNamedFunction)(self.raw, key.as_ptr());
                if f == Val::NULL || (api.LLVMIsDeclaration)(f) != 0
                    || (api.LLVMGlobalGetValueType)(f) != expected
                {
                    return Err(format!("invalid initializer {body}"));
                }
                list.push((f, *retry));
            }
            let helper = c"lumen_v1_initialize".as_ptr();
            let existing = (api.LLVMGetNamedFunction)(self.raw, helper);
            if (api.LLVMGetNamedGlobal)(self.raw, helper) != Val::NULL ||
                (existing != Val::NULL && ((api.LLVMIsDeclaration)(existing) == 0
                    || (api.LLVMGlobalGetValueType)(existing) != guard_ty))
            {
                return Err("invalid initialization service declaration".into());
            }
            if (api.LLVMGetNamedFunction)(self.raw, symbol.as_ptr()) != Val::NULL
                || (api.LLVMGetNamedGlobal)(self.raw, symbol.as_ptr()) != Val::NULL
            {
                return Err("duplicate startup or initialization service".into());
            }
            if symbol.as_bytes() == b"lumen_v1_initialize" {
                return Err("cannot export the initialization service".into());
            }
            let entry = (api.LLVMAddFunction)(self.raw, symbol.as_ptr(), signature(&mut []));
            if self.contract.elf {
                let section = CString::new(format!(".text.{name}")).unwrap();
                (api.LLVMSetSection)(entry, section.as_ptr());
            }
            let b = (api.LLVMCreateBuilderInContext)(self.context);
            let block = || (api.LLVMAppendBasicBlockInContext)(self.context, entry, anon);
            (api.LLVMPositionBuilderAtEnd)(b, block());
            let zero = (api.LLVMConstNull)(word);
            if !list.is_empty() {
                let init = if existing != Val::NULL { existing }
                    else { (api.LLVMAddFunction)(self.raw, helper, guard_ty) };
                for (body, retry) in list {
                    (api.LLVMSetLinkage)(body, 8);
                    let guard = shared.as_deref().unwrap_or(c"lumen_guard");
                    let storage = (api.LLVMAddGlobal)(self.raw, wide, guard.as_ptr());
                    (api.LLVMSetInitializer)(storage, (api.LLVMConstNull)(wide));
                    (api.LLVMSetAlignment)(storage, 4);
                    (api.LLVMSetLinkage)(storage, if shared.is_some() { 3 } else { 8 });
                    let mut args = [storage, (api.LLVMConstInt)(word, retry as u64, 0), body,
                                    (api.LLVMConstNull)(ptr)];
                    let code = (api.LLVMBuildCall2)(b, guard_ty, init, args.as_mut_ptr(), 4, anon);
                    let ok = (api.LLVMBuildICmp)(b, 32, code, zero, anon); // LLVMIntEQ
                    let (next, failed) = (block(), block());
                    (api.LLVMBuildCondBr)(b, ok, next, failed);
                    (api.LLVMPositionBuilderAtEnd)(b, failed);
                    (api.LLVMBuildRet)(b, code);
                    (api.LLVMPositionBuilderAtEnd)(b, next);
                }
            }
            (api.LLVMBuildRet)(b, zero);
            (api.LLVMDisposeBuilder)(b);
        }
        self.verify()
    }
}

impl Module {
    /// Wrap an exact double entry with a lazy initialization check. The guard
    /// is shared across exports of one source identity and internalized by
    /// seal_state. The public ABI is status(args..., double *out).
    pub fn guard_numeric(
        &mut self, name: &str, arity: usize, body: &str, identity: &str, retry: bool,
    ) -> Result<(), String> {
        let api = self.api;
        let anon = c"".as_ptr();
        let symbol = public_symbol(name)?;
        let guard = format!("lumen_state_guard_{identity}");
        let start = "lumen_lazy_start";
        let private = c"lumen_lazy_body";
        // SAFETY: all handles are in this module. Verify the exact entry
        // signature before constructing the guarded call and typed store.
        unsafe {
            let word = (api.LLVMIntTypeInContext)(self.context, 32);
            let double = (api.LLVMDoubleTypeInContext)(self.context);
            let ptr = (api.LLVMPointerTypeInContext)(self.context, 0);
            let mut types = vec![double; arity];
            let fty = (api.LLVMFunctionType)(double, types.as_mut_ptr(), arity as u32, 0);
            let callee = (api.LLVMGetNamedFunction)(self.raw, symbol.as_ptr());
            if callee == Val::NULL || (api.LLVMIsDeclaration)(callee) != 0
                || (api.LLVMGlobalGetValueType)(callee) != fty
                || (api.LLVMGetNamedFunction)(self.raw, private.as_ptr()) != Val::NULL
                || (api.LLVMGetNamedGlobal)(self.raw, private.as_ptr()) != Val::NULL
                || (api.LLVMGetNamedFunction)(self.raw, public_symbol(&guard)?.as_ptr()) != Val::NULL
                || (api.LLVMGetNamedGlobal)(self.raw, public_symbol(&guard)?.as_ptr()) != Val::NULL
            {
                return Err(format!("invalid checked numeric entry {name}"));
            }
            self.start(start, &[(body.to_owned(), retry)], Some(&guard))?;
            let ensure = (api.LLVMGetNamedFunction)(self.raw, public_symbol(start)?.as_ptr());
            (api.LLVMSetLinkage)(ensure, 8);
            (api.LLVMSetValueName2)(callee, private.as_ptr(), private.to_bytes().len());
            (api.LLVMSetLinkage)(callee, 8);
            types.push(ptr);
            let sig = (api.LLVMFunctionType)(word, types.as_mut_ptr(), types.len() as u32, 0);
            let entry = (api.LLVMAddFunction)(self.raw, symbol.as_ptr(), sig);
            let b = (api.LLVMCreateBuilderInContext)(self.context);
            let block = || (api.LLVMAppendBasicBlockInContext)(self.context, entry, anon);
            let (begin, ready, failure) = (block(), block(), block());
            (api.LLVMPositionBuilderAtEnd)(b, begin);
            let status = (api.LLVMBuildCall2)(b, (api.LLVMGlobalGetValueType)(ensure), ensure,
                                               std::ptr::null_mut(), 0, anon);
            let zero = (api.LLVMConstNull)(word);
            let ok = (api.LLVMBuildICmp)(b, 32, status, zero, anon);
            (api.LLVMBuildCondBr)(b, ok, ready, failure);
            (api.LLVMPositionBuilderAtEnd)(b, failure);
            (api.LLVMBuildRet)(b, status);
            (api.LLVMPositionBuilderAtEnd)(b, ready);
            let mut args: Vec<_> = (0..arity as u32).map(|i| (api.LLVMGetParam)(entry, i)).collect();
            let value = (api.LLVMBuildCall2)(b, fty, callee, args.as_mut_ptr(), arity as u32, anon);
            let out = (api.LLVMGetParam)(entry, arity as u32);
            let store = (api.LLVMBuildStore)(b, value, out);
            (api.LLVMSetAlignment)(store, 1);
            (api.LLVMBuildRet)(b, zero);
            (api.LLVMDisposeBuilder)(b);
        }
        self.verify()
    }
}
