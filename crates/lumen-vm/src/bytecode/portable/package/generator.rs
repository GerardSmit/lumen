//! Explicit single-value suspension. The ordinary register verifier checks
//! all suffixes before any frame starts. No borrowed register bank or native
//! return address survives a yield.
use super::super::{Execute, Exit};
use super::{reserved, Error, Inputs, Key, Kind, Module, Result};
use crate::exec::{Body, Coroutine, Delivery, Resume, Suspend};
use alloc::vec::Vec;

pub(super) enum Owner<'a> {
    Module(&'a Module),
    #[cfg(feature = "portable-reload")]
    Version(super::reload::Pin<'a>),
}

impl Owner<'_> {
    fn with<T>(&self, f: impl FnOnce(&Module) -> Result<T>) -> Result<T> {
        match self {
            Self::Module(module) => f(module),
            #[cfg(feature = "portable-reload")]
            Self::Version(pin) => pin.with(f),
        }
    }
}

struct Frame<'a> {
    owner: Owner<'a>,
    key: Key,
    regs: Vec<f64>,
    pc: usize,
    dest: usize,
}

/// A suspended frame owns its arguments, captures and snapshot of host
/// state. On a reloadable slot it also keeps the original module alive.
pub struct Generator<'a>(Coroutine<Frame<'a>>);

impl Module {
    pub fn generator(&self, key: Key, inputs: Inputs<'_>) -> Result<Generator<'_>> {
        Generator::new(Owner::Module(self), key, inputs)
    }
}

impl<'a> Generator<'a> {
    pub(super) fn new(owner: Owner<'a>, key: Key, inputs: Inputs<'_>) -> Result<Self> {
        let regs = owner.with(|module| {
            let entry = module.resolve(key)?;
            if entry.signature.kind != Kind::Generator {
                return Err(Error::Entry);
            }
            let n = entry.signature.frame as usize;
            let mut regs = reserved(n)?;
            regs.resize(n, 0.0);
            module.bind(entry, inputs, &mut regs)?;
            Ok(regs)
        })?;
        Ok(Self(Coroutine::new(Frame {
            owner,
            key,
            regs,
            pc: 0,
            dest: 0,
        })))
    }

    pub fn done(&self) -> bool {
        self.0.done()
    }

    /// The initial Next argument is ignored. A later Next supplies the
    /// value returned by the yield. No handler can intercept a forced
    /// Return or Throw in this profile. Completion releases the pin.
    pub fn resume(&mut self, signal: Resume<f64>) -> Result<Suspend<f64>> {
        let mut fault = None;
        let result = self.0.resume(&mut fault, signal);
        match fault {
            Some(error) => Err(error),
            None => Ok(result),
        }
    }
}

impl Body<Option<Error>, f64> for Frame<'_> {
    fn deliver(&mut self, signal: Resume<f64>) -> Delivery<f64> {
        match signal {
            Resume::Next(x) => {
                self.regs[self.dest] = x;
                Delivery::Run {
                    pending_throw: None,
                }
            }
            Resume::Return(x) => Delivery::Finish(Suspend::Done(x)),
            Resume::Throw(x) => Delivery::Finish(Suspend::Throw(x)),
        }
    }

    fn run(&mut self, fault: &mut Option<Error>, _: Option<f64>) -> Suspend<f64> {
        let result = self.owner.with(|module| {
            let program = module.program(module.resolve(self.key)?)?;
            Ok(program.walk(&mut Execute(&mut self.regs), self.pc, true)?)
        });
        match result {
            Ok(Exit::Returned(x)) => Suspend::Done(x),
            Ok(Exit::Yield { pc, reg, value }) => {
                self.dest = reg;
                self.pc = pc;
                Suspend::Yield(value)
            }
            Err(err) => {
                *fault = Some(err);
                Suspend::Done(0.0)
            }
        }
    }
}
