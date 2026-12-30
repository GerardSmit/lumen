//! Luau errors: any value can be thrown.

use crate::value::Value;

/// How an error came about, which decides whether the dispatch loop prefixes a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrKind {
    /// A runtime error message (`luaG_runerror` / `luaL_error`): raised from a Luau frame, the
    /// loop prefixes `chunk:line: `; raised by a native, it stays as is.
    Runtime,
    /// A value thrown by `error(v, level)`, already positioned as `error` asked.
    Thrown,
    /// An error passing out of a Luau call made by a native: positioned and traced already.
    Passing,
}

#[derive(Clone, Debug)]
pub struct LuauError {
    pub value: Value,
    pub kind: ErrKind,
}

impl LuauError {
    /// A runtime error with `msg`.
    pub fn rt(msg: impl AsRef<[u8]>) -> LuauError {
        LuauError {
            value: Value::str(msg),
            kind: ErrKind::Runtime,
        }
    }

    /// An error of the VM itself (`luaG_runerror`), as opposed to one of a library function: while a
    /// native runs it has no position.
    pub fn core(msg: impl AsRef<[u8]>) -> LuauError {
        LuauError::thrown(Value::str(msg))
    }

    /// The error of a VM operation that a native used, as [`LuauError::core`].
    pub fn unpositioned(mut self) -> LuauError {
        if self.kind == ErrKind::Runtime {
            self.kind = ErrKind::Thrown;
        }
        self
    }

    pub fn thrown(value: Value) -> LuauError {
        LuauError {
            value,
            kind: ErrKind::Thrown,
        }
    }

    /// The message, when the error value is a string or a number.
    pub fn message(&self) -> String {
        match &self.value {
            Value::Str(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
            Value::Num(n) => crate::number::num_to_string(*n),
            // A native error (`bind::native_error`) carries its text in `message`.
            Value::Table(g) => match crate::obj::table(g).get_str(b"message") {
                Value::Str(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
                _ => "(table error object)".to_string(),
            },
            v => format!("({} error object)", v.type_name()),
        }
    }
}

impl std::fmt::Display for LuauError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for LuauError {}

pub type LResult<T> = Result<T, LuauError>;
