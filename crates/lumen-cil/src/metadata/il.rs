//! A decoded IL method body: the instruction stream (prefixes folded into the instruction they
//! modify), the local variable types and the exception-handling clauses.

use std::collections::HashMap;

use cildec::{ExceptionHandler, FoldedInstruction};

use super::assembly::{Assembly, Result};
use super::sig::SigType;

pub struct IlBody {
    pub max_stack: u16,
    pub init_locals: bool,
    pub locals: Vec<SigType>,
    pub insns: Vec<FoldedInstruction>,
    /// IL offset of an instruction to its index in `insns`.
    pub index_of: HashMap<u32, usize>,
    pub handlers: Vec<ExceptionHandler>,
    pub code_size: u32,
}

impl IlBody {
    /// The body of `MethodDef` `rid`; `None` for abstract, runtime and extern methods.
    pub fn decode(asm: &Assembly, rid: u32) -> Result<Option<IlBody>> {
        let Some(body) = asm.method_body(rid)? else { return Ok(None) };
        let locals = match body.local_var_sig {
            Some(t) if !t.is_null() => asm.local_sig(t)?,
            _ => Vec::new(),
        };
        let mut insns = Vec::new();
        for i in body.folded_instructions() {
            insns.push(i.map_err(|e| format!("bad IL in {}: {e:?}", asm.method_name(rid)))?);
        }
        let index_of = insns.iter().enumerate().map(|(i, f)| (f.first_offset, i)).collect();
        Ok(Some(IlBody {
            max_stack: body.max_stack,
            init_locals: body.flags.init_locals(),
            locals,
            insns,
            index_of,
            handlers: body.exception_handlers.clone(),
            code_size: body.code.len() as u32,
        }))
    }
}
