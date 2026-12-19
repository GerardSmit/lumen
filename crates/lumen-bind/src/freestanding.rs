//! C declarations for standalone hosts. A binding has no VM pointer, closure
//! environment or hidden allocator. Generating declarations never retains a
//! Rust function address in the emitted program.
use crate::{FnDesc, Scalar};
use alloc::{format, string::String, vec::Vec};
#[cfg(test)]
use alloc::vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Argument {
    Scalar(Scalar),
    /// A signed 64-bit lane is never routed through a hosted double.
    #[cfg(feature = "integer-output")]
    I64,
    /// Read-only, borrowed for the duration of this call. The native host
    /// receives a pointer followed by a byte count and cannot retain either.
    Bytes,
}

#[derive(Clone, Debug)]
pub struct Native {
    pub symbol: String,
    pub args: Vec<Argument>,
    pub result: Scalar,
    pub may_unwind: bool,
}

impl Native {
    /// Lower a regular `#[op]` whose scalar entry never takes optional,
    /// rest, receiver or boxed arguments. The linker resolves the C name.
    pub fn from_op(desc: &FnDesc, symbol: &str) -> Result<Self, String> {
        let scalar = desc.scalar.ok_or("operation needs a hosted trampoline")?;
        if usize::from(desc.min_pos) != scalar.args.len() || desc.max_pos != desc.min_pos {
            return Err("unboxed C operations require a fixed argument list".into());
        }
        Self::new(symbol, scalar.args.iter().copied().map(Argument::Scalar).collect(), scalar.ret)
    }

    /// The default allows unwinding. The provider must guarantee a returning
    /// or aborting C implementation before a caller may clear that flag.
    pub fn new(symbol: &str, args: Vec<Argument>, result: Scalar) -> Result<Self, String> {
        if symbol.is_empty() || !symbol.bytes().enumerate().all(|(i, b)| {
            b == b'_' || b.is_ascii_alphabetic() || (i != 0 && b.is_ascii_digit())
        }) {
            return Err(format!("invalid native symbol {symbol:?}"));
        }
        if args.contains(&Argument::Scalar(Scalar::Void)) {
            return Err("a void native parameter is invalid".into());
        }
        Ok(Self { symbol: symbol.into(), args, result, may_unwind: true })
    }

    /// Requires `<stdint.h>`. Callbacks and collector polls are not allowed
    /// during the borrow. A callback-capable binding needs a separate ABI.
    pub fn declaration(&self) -> String {
        fn c_type(kind: Scalar) -> &'static str {
            match kind {
                Scalar::F64 => "double",
                Scalar::I32 | Scalar::Bool => "int32_t",
                Scalar::U32 => "uint32_t",
                Scalar::Void => "void",
            }
        }
        let params = self.args.iter().map(|arg| match arg {
            Argument::Scalar(ty) => c_type(*ty),
            #[cfg(feature = "integer-output")]
            Argument::I64 => "int64_t",
            Argument::Bytes => "const uint8_t *, uint32_t",
        }).collect::<Vec<_>>().join(", ");
        format!("{} {}({});", c_type(self.result), self.symbol,
                if params.is_empty() { "void" } else { &params })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "integer-output")]
    #[test]
    fn exact_integer_output() {
        for (arg, ty) in [(Argument::I64, "int64_t"), (Argument::Scalar(Scalar::I32), "int32_t")] {
            let import = Native::new("sink", vec![arg], Scalar::Void).unwrap();
            assert_eq!(import.declaration(), format!("void sink({ty});"));
        }
    }

    #[test]
    fn c_signatures() {
        let digest = Native::new("checksum", vec![Argument::Bytes], Scalar::U32).unwrap();
        assert!(digest.may_unwind);
        assert_eq!(digest.declaration(), "uint32_t checksum(const uint8_t *, uint32_t);");
        assert!(Native::new("bad name", vec![], Scalar::Void).is_err());
        assert!(Native::new("a", vec![Argument::Scalar(Scalar::Void)], Scalar::I32).is_err());
    }
}
