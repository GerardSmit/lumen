//! A closed entry can send UTF-8 fragments and signed integers to typed
//! host imports and return a status. No OS, FILE, allocator or VM callback
//! is assumed. The frontend owns evaluation order and exceptional control.
use super::{numeric::{span_arguments, ImportKind}, Function, FunctionBuilder, Signature, Type};
use super::super::Compiler;

#[derive(Clone, Copy)]
pub(in crate::bytecode::jit::llvm) struct Bindings {
    out: u32,
    err: Option<u32>,
    integer: Option<u32>,
}

/// Each write is a synchronous borrow. The host cannot keep its address or
/// use the borrow to call back into the compiled module.
pub struct Writer<'a, 'ir> {
    compiler: &'a mut Compiler,
    b: &'a mut FunctionBuilder<'ir>,
    ids: Bindings,
}

/// An integer in the current native function. Only operations verified by
/// the same scalar lowering used by standalone exports may produce it.
#[cfg(feature = "aot-integers")]
#[derive(Clone, Copy)]
pub struct Integer<'ir>(lumen_codegen::Value, std::marker::PhantomData<fn(&'ir ()) -> &'ir ()>);

#[cfg(feature = "aot-integers")]
impl<'ir> Writer<'_, 'ir> {
    pub fn integer(&mut self, n: i64) -> Integer<'ir> {
        Integer(self.b.iconst(Type::I64, n), std::marker::PhantomData)
    }

    pub fn write_integer(&mut self, x: Integer<'ir>) -> Result<(), String> {
        self.number(x.0)
    }

    /// The inputs must come from this same writer. Accept only simple
    /// integer expressions whose bytecode reads registers B and/or C.
    pub fn arithmetic<L: super::Lang>(
        &mut self, p: &super::Proto<L>, i: &super::Insn,
        mut value: impl FnMut(usize) -> Option<Integer<'ir>>,
    ) -> Result<Integer<'ir>, String> {
        use super::{step, Arg, ArithOp, Op};
        if !L::WRAPPING_I64 || !(matches!(i.op(), None | Some(Op::Neg))
            || i.op().is_some_and(|op| ArithOp::of(op).is_some()))
        {
            return Err("unproved integer stream operation".into());
        }
        let tag = L::JIT.and_then(|s| s.int_tag).ok_or("no integer lane")?;
        let mut regs = [None; 256];
        for r in [i.b(), i.c()] {
            regs[r] = value(r).map(|Integer(v, _)| Arg { v, tag });
        }
        step::<L>(self.b, p, &mut regs, i)?;
        let result = regs[i.a()].filter(|x| x.tag == tag).ok_or("expected an integer result")?;
        Ok(Integer(result.v, std::marker::PhantomData))
    }
}

impl Writer<'_, '_> {
    pub fn location(&mut self, line: u32, column: u32) {
        self.b.set_source(line, u16::try_from(column).unwrap_or(0));
    }

    fn emit(&mut self, id: u32, text: &str) -> Result<(), String> {
        let span = self.compiler.byte_span(text.as_bytes())?;
        let args = span_arguments(self.b, span);
        let target = self.b.func.import_function(ImportKind::Write.signature(), id);
        self.b.call_fn(target, &args);
        Ok(())
    }

    pub fn write(&mut self, text: &str) -> Result<(), String> {
        self.emit(self.ids.out, text)
    }

    pub fn diagnostic(&mut self, text: &str) -> Result<(), String> {
        self.emit(self.ids.err.ok_or("no diagnostic stream binding")?, text)
    }

    /// The host prints decimal digits only. The frontend emits separators.
    pub fn decimal(&mut self, value: i64) -> Result<(), String> {
        let number = self.b.iconst(Type::I64, value);
        self.number(number)
    }

    fn number(&mut self, number: lumen_codegen::Value) -> Result<(), String> {
        let id = self.ids.integer.ok_or("no signed integer stream binding")?;
        let target = self.b.func.import_function(ImportKind::Output(Type::I64).signature(), id);
        self.b.call_fn(target, &[number]);
        Ok(())
    }
}

impl Compiler {
    pub fn select_stream(
        &mut self,
        out: (&str, &str),
        err: Option<(&str, &str)>,
        integer: Option<(&str, &str)>,
    ) -> Result<(), String> {
        if self.stream.is_some() || !self.closed || self.max_depth.is_some()
            || self.params.is_some() || self.record_parameter() || !self.native.is_empty()
        {
            return Err("expected a closed stream entry with no parameters".into());
        }
        let mut bind = |(name, symbol): (&str, &str), kind| -> Result<u32, String> {
            self.register_import(name, symbol, kind, true)?;
            Ok(self.native[name].0)
        };
        let out = bind(out, ImportKind::Write)?;
        let err = err.map(|pair| bind(pair, ImportKind::Write)).transpose()?;
        let integer = integer.map(|pair| bind(pair, ImportKind::Output(Type::I64))).transpose()?;
        self.stream = Some(Bindings { out, err, integer });
        Ok(())
    }

    pub fn stream(&self) -> bool { self.stream.is_some() }

    pub fn add_stream(
        &mut self, name: &str, body: impl FnOnce(&mut Writer<'_, '_>) -> Result<i32, String>,
    ) -> Result<(), String> {
        if !self.wants_function(name) {
            return Err(format!("expected stream entry {name}"));
        }
        let ids = self.stream.ok_or("no stream bindings")?;
        let symbol = self.export_symbol(name)?;
        let sig = Signature::new(vec![], vec![Type::I32]);
        let mut f = Function::new(symbol, sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let status = body(&mut Writer { compiler: self, b: &mut b, ids })?;
        let value = b.iconst(Type::I32, i64::from(status));
        b.ret(&[value]);
        b.finish();
        self.module.define_aligned(symbol, &f, &[], 0)?;
        self.exported = Some((symbol.to_owned(), sig));
        self.compiled += 1;
        self.max_frames = Some(1);
        Ok(())
    }
}
