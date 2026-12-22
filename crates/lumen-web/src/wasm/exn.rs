//! Exception handling: thrown exceptions, the handlers of `try_table` and of the legacy `try`, and
//! the interpreter's search for the one that catches. An exception unwinds as [`Abort::Throw`], so
//! it crosses calls, native frames and the host the way a trap does, and only an interpreted frame
//! with a handler stops it.

use std::cell::OnceCell;
use std::fmt;
use std::rc::Rc;

use lumen_js::embed::Value;

use super::exec::{do_branch, read_uleb, Ctrl, Val};

/// Why a call ended without results.
#[derive(Clone)]
pub enum Abort {
    /// A trap, which wasm code cannot catch.
    Trap(String),
    /// A host error that wasm code must not catch.
    Host(Value),
    Throw(Rc<Exn>),
}

impl From<String> for Abort {
    fn from(message: String) -> Abort {
        Abort::Trap(message)
    }
}

impl From<&str> for Abort {
    fn from(message: &str) -> Abort {
        Abort::Trap(message.into())
    }
}

impl fmt::Display for Abort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Abort::Trap(message) => f.write_str(message),
            Abort::Host(_) => f.write_str("wasm: an imported function failed"),
            Abort::Throw(exn) => write!(f, "wasm: uncaught exception of tag {}", exn.tag),
        }
    }
}

impl fmt::Debug for Abort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A thrown exception: the store address of its tag and its payload.
pub struct Exn {
    pub tag: usize,
    pub args: Rc<[Val]>,
    /// The host object of this exception, once the host has seen it. The object shares `args` but
    /// does not refer back to the `Exn`, so the two form no cycle.
    pub object: OnceCell<Value>,
}

impl Exn {
    pub fn new(tag: usize, args: impl Into<Rc<[Val]>>) -> Rc<Exn> {
        Rc::new(Exn {
            tag,
            args: args.into(),
            object: OnceCell::new(),
        })
    }

    /// The exception of a host object, which it keeps.
    pub fn of_object(tag: usize, args: Rc<[Val]>, object: Value) -> Rc<Exn> {
        Rc::new(Exn {
            tag,
            args,
            object: OnceCell::from(object),
        })
    }
}

impl fmt::Debug for Exn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exn")
            .field("tag", &self.tag)
            .field("args", &self.args)
            .finish()
    }
}

/// The handlers of one `try_table` or legacy `try`, found by the label scan.
#[derive(Debug)]
pub enum Handlers {
    Table {
        clauses: Vec<TableClause>,
        /// Where the block's instructions start, after the clauses.
        body: usize,
    },
    Try {
        arms: Vec<CatchArm>,
        /// The label depth of the `delegate` that ends the block, counted from outside it.
        delegate: Option<usize>,
    },
}

/// A `try_table` clause. `tag` is a tag index of the module, `None` in the `catch_all` forms.
#[derive(Debug)]
pub struct TableClause {
    tag: Option<usize>,
    /// Whether the clause also passes the exception itself (`catch_ref`, `catch_all_ref`).
    by_ref: bool,
    depth: usize,
}

/// A legacy `catch` (or, without a tag, `catch_all`) and where its instructions start.
#[derive(Debug)]
pub struct CatchArm {
    pub tag: Option<usize>,
    pub ip: usize,
}

impl Handlers {
    pub fn legacy() -> Handlers {
        Handlers::Try {
            arms: Vec::new(),
            delegate: None,
        }
    }

    /// Read a `try_table`'s clauses; `ip` is just after its block type.
    pub fn read_table(code: &[u8], ip: &mut usize) -> Result<Handlers, String> {
        let mut clauses = Vec::new();
        for _ in 0..read_uleb(code, ip)? {
            let kind = *code.get(*ip).ok_or("wasm: truncated catch clause")?;
            *ip += 1;
            let tag = if kind < 2 {
                Some(read_uleb(code, ip)? as usize)
            } else {
                None
            };
            let depth = read_uleb(code, ip)? as usize;
            clauses.push(TableClause {
                tag,
                by_ref: kind & 1 != 0,
                depth,
            });
        }
        Ok(Handlers::Table { clauses, body: *ip })
    }
}

/// What a control frame has to do with exceptions.
pub enum Eh<'c> {
    None,
    /// The body of a `try` or `try_table`.
    Try(&'c Handlers),
    /// A legacy catch arm, holding the exception for `rethrow`.
    Caught(Rc<Exn>),
}

/// Find the innermost handler of `exn` in this function's open blocks and enter it: `ctrl` and
/// `stack` are cut back, the caught values pushed, and the address to continue at returned. `Err`
/// passes the exception on to the caller. `tags` maps the module's tag indices to store addresses.
pub(super) fn unwind(
    exn: Rc<Exn>,
    ctrl: &mut Vec<Ctrl<'_>>,
    stack: &mut Vec<Val>,
    tags: &[usize],
) -> Result<usize, Abort> {
    let catches = |tag: Option<usize>| tag.is_none_or(|t| tags.get(t) == Some(&exn.tag));
    let mut open = ctrl.len();
    while open > 0 {
        let at = open - 1;
        open = at;
        let Eh::Try(handlers) = ctrl[at].eh else {
            continue;
        };
        let height = ctrl[at].stack_height;
        match handlers {
            Handlers::Table { clauses, .. } => {
                let Some(clause) = clauses.iter().find(|c| catches(c.tag)) else {
                    continue;
                };
                stack.truncate(height);
                ctrl.truncate(at);
                if clause.tag.is_some() {
                    stack.extend(exn.args.iter().cloned());
                }
                if clause.by_ref {
                    stack.push(Val::Exn(exn));
                }
                let mut ip = 0;
                do_branch(ctrl, stack, &mut ip, clause.depth)?;
                return Ok(ip);
            }
            Handlers::Try {
                delegate: Some(depth),
                ..
            } => {
                // The blocks inside the delegate's target do not see the exception.
                open = at
                    .checked_sub(*depth)
                    .ok_or("wasm: delegate depth out of range")?;
            }
            Handlers::Try {
                arms,
                delegate: None,
            } => {
                let Some(arm) = arms.iter().find(|a| catches(a.tag)) else {
                    continue;
                };
                stack.truncate(height);
                ctrl.truncate(at + 1);
                if arm.tag.is_some() {
                    stack.extend(exn.args.iter().cloned());
                }
                ctrl[at].eh = Eh::Caught(exn);
                return Ok(arm.ip);
            }
        }
    }
    Err(Abort::Throw(exn))
}

#[cfg(test)]
#[path = "exn_tests.rs"]
mod tests;
