//! Machine code for the regular expressions that a program has as constants: the code that the JIT makes of them as
//! well, see [`pattern`]. The runtime finds it by the constants that the expression is made of, and matches without it
//! where there is none.
use super::program::{Build, Host};
use crate::aot_abi::{self, dynamic as abi};
use crate::bytecode::jit::pattern;
use crate::ir;
use lumen_codegen::{Signature, Type};
use lumen_common::regex::js::{compile, elements, Flags};
use lumen_common::regex::{native::Width, Regex};
use std::collections::BTreeSet;

const CODE: u32 = (1 << 27) + 0x68_0000;
const TABLES: u32 = CODE + (MOST << 2);
/// The most expressions with code.
const MOST: u32 = 1 << 16;
/// The most instructions of the code for one kind of text.
const LARGE: usize = 6000;

/// The source and the flags of each expression.
pub(super) type Found = BTreeSet<(Vec<u8>, Vec<u8>)>;

/// The expressions that the program has as constants. Only as long as it is not unfolded.
pub(super) fn constants(program: &ir::Module) -> Found {
    program.functions.iter().flat_map(|f| &f.code).filter_map(|i| match &i.op {
        ir::Op::Literal { value, .. } => match &**value {
            ir::Const::Regex { source, flags } => Some((source.clone(), flags.clone())),
            _ => None,
        },
        _ => None,
    }).collect()
}

fn read(source: &[u8], flags: &[u8]) -> Option<(Regex, bool)> {
    let (source, flags) = (std::str::from_utf8(source).ok()?, std::str::from_utf8(flags).ok()?);
    let flags = Flags::parse(flags).ok()?;
    Some((compile(elements(source, flags.unicode), &flags).ok()?, flags.unicode))
}

/// Define the code of `found`. Returns the constants of each expression, and the numbers of the code there is, for
/// `lumen_v1_module_code`: four times the place of the expression, and the width of the elements of the text.
pub(super) fn define(build: &mut Build<'_>, found: Found) -> Result<(Vec<[u32; 2]>, Vec<u32>), String> {
    let (mut records, mut codes) = (Vec::new(), Vec::new());
    let units = build.ir.rules.units();
    if units == aot_abi::BYTES || found.is_empty() { return Ok((records, codes)); }
    let helpers = build.declare_host(Host::PatternGrow)?;
    build.declare_host(Host::PatternPoll)?;
    // The runtime searches the constants.
    let mut all: Vec<_> = found.into_iter().take(MOST as usize).filter_map(|(source, flags)| {
        let regex = read(&source, &flags)?;
        Some(([source, flags].map(|text| build.pool.add(&ir::Const::Text(text))), regex))
    }).collect();
    all.sort_by_key(|(constants, _)| *constants);
    for (constants, (regex, unicode)) in all {
        let number = records.len() as u32;
        records.push(constants);
        let Some(form) = regex.form().filter(|_| !regex.is_text()) else { continue };
        let wide = if unicode || units != aot_abi::UTF16 { Width::Four } else { Width::Two };
        for width in [Width::One, wide] {
            let n = number << 2 | width as u32;
            let Ok((code, tables)) = pattern::ahead(&form, width, helpers, TABLES + n) else { continue };
            if code.insts.len() > LARGE { continue; }
            build.module.byte_literal(TABLES + n, &tables)?;
            build.module.define_local(CODE + n, &code, &[0], &[], 0, true)?;
            build.module.callback(CODE + n, CODE + n, &Signature::new(vec![Type::I64], vec![Type::I64]), &[0])?;
            codes.push(n);
        }
    }
    Ok((records, codes))
}

/// The symbol of the code with this number.
pub(super) fn symbol(n: u32) -> u32 { CODE + n }

const _: () = assert!(Host::PatternPoll as u32 == Host::PatternGrow as u32 + 1 && MOST << 2 < abi::PATTERN_CODE);
