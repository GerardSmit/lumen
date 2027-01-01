//! Contracts for calls across a freestanding C ABI. The shared IR keeps
//! addresses in I64 values. Only the LLVM boundary chooses a pointer width.
use super::{abi::Abi, api::*, public_symbol, Module};
use lumen_codegen::ir::{Signature, Type};
use std::collections::BTreeMap;
use std::ffi::CString;

/// C calls can unwind unless the entire implementation, including callbacks,
/// is known to abort or return instead.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unwind {
    #[default]
    May,
    Never,
}

/// Each pair gives a zero-based parameter number and its guaranteed alignment
/// in bytes. Use 1 for an opaque handle or an unknown layout. A pointer result
/// is represented by a single I64 in shared IR.
#[derive(Clone, Copy, Debug, Default)]
pub struct Import<'a> {
    pub pointers: &'a [(usize, u32)],
    pub pointer_result: Option<u32>,
    pub unwind: Unwind,
}

pub(super) struct Helper {
    pub name: String,
    pub sig: Signature,
    pub abi: Abi,
    pub unwind: Unwind,
}

#[derive(Default)]
pub(super) struct Contract {
    pub functions: BTreeMap<u32, Helper>,
    pub data: BTreeMap<u32, (CString, u32)>,
    pub callbacks: BTreeMap<u32, (u32, CString)>,
    pub indirect: Vec<(Signature, Abi)>,
    pub elf: bool,
    pub aligned: bool,
}

impl Contract {
    pub fn reserved(&self, name: &std::ffi::CStr) -> bool {
        self.functions.values().any(|h| h.name.as_bytes() == name.to_bytes())
            || self.data.values().any(|(n, _)| n.as_c_str() == name)
    }
}

pub(super) fn check_align(bytes: u32) -> Result<(), String> {
    if !bytes.is_power_of_two() || bytes > 1 << 29 {
        return Err(format!("invalid LLVM pointer alignment {bytes}"));
    }
    Ok(())
}

impl Abi {
    pub fn aligned(params: &[(usize, u32)]) -> Result<Self, String> {
        let mut abi = Self::default();
        for &(i, align) in params {
            check_align(align)?;
            if abi.align.insert(i, align).is_some() {
                return Err(format!("duplicate pointer parameter {i}"));
            }
            abi.pointers.push(i);
        }
        Ok(abi)
    }
}

impl Module {
    /// Opt in before adding definitions. The image uses an ELF linker with
    /// section GC and an aborting, non-unwinding lumen_trap implementation.
    /// Hosted VM code does not opt in.
    pub fn freestanding_elf(&mut self) {
        self.contract.elf = true;
    }

    /// Every access is at a multiple of its size, or of 4 bytes when it is larger, except those that say
    /// [`Bytes`](lumen_codegen::Holds::Bytes) or [`Loose`](lumen_codegen::Holds::Loose). Without this, code for a
    /// processor that has only aligned accesses reads each word byte by byte. Opt in before adding definitions.
    pub fn aligned_memory(&mut self) {
        self.contract.aligned = true;
    }

    fn import_name(&self, symbol: &str, old: String) -> Result<CString, String> {
        let name = public_symbol(symbol)?;
        let old = CString::new(old).unwrap();
        // SAFETY: both names are terminated and the module is alive.
        let used = unsafe {
            [name.as_ptr(), old.as_ptr()].into_iter().any(|s| {
                (self.api.LLVMGetNamedFunction)(self.raw, s) != Val::NULL
                    || (self.api.LLVMGetNamedGlobal)(self.raw, s) != Val::NULL
            })
        };
        if used || self.contract.reserved(&name) {
            return Err(format!("duplicate or late LLVM import {symbol:?}"));
        }
        Ok(name)
    }

    /// Register a named C function before emitting any of its callers.
    /// Matching declarations are emitted only when referenced.
    pub fn import(
        &mut self,
        id: u32,
        name: &str,
        sig: Signature,
        contract: Import<'_>,
    ) -> Result<(), String> {
        if id >= lumen_codegen::atomics::ADD32
            || self.locals.contains_key(&id)
            || self.contract.functions.contains_key(&id)
        {
            return Err(format!("duplicate or reserved LLVM import id {id}"));
        }
        self.import_name(name, format!("lumen_import_{id}"))?;
        let mut abi = Abi::aligned(contract.pointers)?;
        for &i in &abi.pointers {
            if sig.params.get(i) != Some(&Type::I64) {
                return Err(format!("expected an I64 address at parameter {i}"));
            }
        }
        if let Some(alignment) = contract.pointer_result {
            check_align(alignment)?;
            if sig.results != [Type::I64] {
                return Err("pointer result requires one I64".into());
            }
            abi.pointer_result = Some(alignment);
        }
        self.contract.functions.insert(id, Helper {
            name: name.into(),
            sig,
            abi,
            unwind: contract.unwind,
        });
        Ok(())
    }

    /// Give an existing local a checked native address. Only its C signature
    /// crosses the boundary. The last, private frame argument stays private.
    pub fn callback(&mut self, symbol: u32, local: u32, sig: &Signature, pointers: &[usize]) -> Result<(), String> {
        let (actual, abi) = self.locals.get(&local).ok_or("missing local callback body")?;
        if actual != sig || abi.pointers != pointers || !abi.packs.is_empty()
            || abi.vector_return || actual.results.len() > 1 {
            return Err("local callback has a different C signature".into());
        }
        if self.contract.data.contains_key(&symbol) || self.contract.callbacks.contains_key(&symbol) {
            return Err(format!("duplicate LLVM address id {symbol}"));
        }
        let name = CString::new(format!("lumen_local_{local}")).unwrap();
        self.contract.callbacks.insert(symbol, (local, name));
        Ok(())
    }

    /// Calls through an address with this signature reach functions that take native pointers at
    /// `pointers`. Register it before any caller: a target with other than 64-bit pointers passes
    /// an I64 differently, and WebAssembly checks the signature of every indirect call.
    pub fn indirect(&mut self, sig: &Signature, pointers: &[usize]) -> Result<(), String> {
        if let Some(i) = pointers.iter().find(|&&i| sig.params.get(i) != Some(&Type::I64)) {
            return Err(format!("expected an I64 address at parameter {i}"));
        }
        if self.contract.indirect.iter().any(|(known, _)| known == sig) {
            return Err("duplicate indirect call signature".into());
        }
        let abi = Abi { pointers: pointers.to_vec(), ..Abi::default() };
        self.contract.indirect.push((sig.clone(), abi));
        Ok(())
    }

    /// Resolve SymbolAddr as the address of an external object. The linker
    /// performs a native pointer relocation, without an intermediate I64 slot.
    pub fn import_data(&mut self, id: u32, name: &str, alignment: u32) -> Result<(), String> {
        check_align(alignment)?;
        if self.contract.data.contains_key(&id) || self.contract.callbacks.contains_key(&id) {
            return Err(format!("duplicate LLVM data id {id}"));
        }
        let name = self.import_name(name, format!("lumen_symbol_{id}"))?;
        self.contract.data.insert(id, (name, alignment));
        Ok(())
    }

    /// Define an export with explicit lower bounds on base pointer alignment.
    /// See also [Self::define_with_frame] for the private trailing argument.
    pub fn define_aligned(
        &mut self,
        symbol: &str,
        function: &lumen_codegen::Function,
        params: &[(usize, u32)],
        frame_bytes: u32,
    ) -> Result<(), String> {
        let abi = Abi::aligned(params)?;
        super::lower::define(self, public_symbol(symbol)?, function.clone(), &abi, frame_bytes, None)
    }
}
