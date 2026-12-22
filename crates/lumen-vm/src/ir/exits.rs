//! Ways out of the code being written.
//!
//! A jump or a return can leave loops, handlers, iterators and blocks that must run some code last.
//! A frontend opens and closes these as it writes them. [`Builder::exit`] and [`Builder::exit_return`]
//! then write everything a way out has to do before it arrives.
use super::{Args, Builder, Compare, Const, Intrinsic, Label, Op, Reg, Spread};
use crate::aot_abi::dynamic as abi;

/// What has to happen when control leaves a part of the code.
#[derive(Clone, Debug, PartialEq)]
pub enum Cleanup {
    /// Close this iterator, with [`super::Op::CloseIterator`].
    Iterator(Reg),
    /// The same with [`super::Op::CloseAsync`].
    AsyncIterator(Reg),
}

/// The registers of a block that runs last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ending {
    /// A number: [`Ending::NORMAL`], [`Ending::FAILED`], or a later one for every other way out.
    pub kind: Reg,
    /// The exception, or the value being returned.
    pub value: Reg,
}

impl Ending {
    pub const NORMAL: f64 = 0.0;
    pub const FAILED: f64 = 1.0;
}

/// How control goes on after a block that runs last.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Way {
    Jump(Label),
    /// Return this many values.
    Return(usize),
}

/// A handler that closes something on errors.
struct Guard {
    cleanup: Cleanup,
    abort: Label,
    error: Reg,
}

struct Finally {
    handler: Label,
    at: Label,
    ending: Ending,
    /// The ways out that stop here. Way `n` is the number `n + 2` in [`Ending::kind`].
    ways: Vec<Way>,
}

enum Entry {
    Targets(Vec<Label>),
    Handler,
    Cleanup(Guard),
    /// The guarded part of a block that runs last.
    Guarded(Finally),
    /// The code that runs last: nothing is left to do when a way out passes it.
    Last(Finally),
}

enum Pass {
    Close(Cleanup),
    Stop { at: Label, ending: Ending, number: usize },
}

/// What is open, innermost last.
#[derive(Default)]
pub(super) struct Exits {
    entries: Vec<Entry>,
    error: Option<String>,
}

impl Exits {
    /// What the frontend did wrong, if anything: the first mistake, or a block left open.
    pub(super) fn problem(&self) -> Option<String> {
        self.error.clone().or_else(|| (!self.entries.is_empty()).then(|| "a block that was opened is never closed".to_string()))
    }

    fn fail(&mut self, why: impl Into<String>) { self.error.get_or_insert_with(|| why.into()); }

    fn top_is(&self, check: impl FnOnce(&Entry) -> bool) -> bool { self.entries.last().is_some_and(check) }
}

impl Builder {
    /// Jumps to these labels stay inside everything opened before this call, and leave everything
    /// opened after it. Open the labels of a loop, a `switch` or a named statement before its body.
    pub fn open_targets(&mut self, labels: &[Label]) { self.exits.entries.push(Entry::Targets(labels.to_vec())); }
    pub fn close_targets(&mut self) {
        if !self.exits.top_is(|e| matches!(e, Entry::Targets(_))) { return self.exits.fail("close_targets does not match open_targets"); }
        self.exits.entries.pop();
    }

    /// Errors continue at `handler`, with the exception in `value`, until [`Self::close_try`].
    pub fn open_try(&mut self, handler: Label, value: Reg) {
        self.emit(Op::Enter { handler, value, cleanup: false });
        self.exits.entries.push(Entry::Handler);
    }
    /// End the part that `handler` guards. Control continues with the next operation.
    pub fn close_try(&mut self) {
        if !self.exits.top_is(|e| matches!(e, Entry::Handler)) { return self.exits.fail("close_try does not match open_try"); }
        self.exits.entries.pop();
        self.leave();
    }

    /// Errors and ways out run `cleanup` until [`Self::close_cleanup`]. The normal end does not.
    pub fn open_cleanup(&mut self, cleanup: Cleanup) {
        let (abort, error) = (self.label(), self.reg());
        self.enter(abort, error);
        self.exits.entries.push(Entry::Cleanup(Guard { cleanup, abort, error }));
    }
    /// Ends the guarded part. After an error the cleanup runs and the error is thrown again, also when
    /// the cleanup fails too. Only a suspended function that is being closed has no error to keep: there
    /// the one of the cleanup is thrown. This code is out of the ordinary flow: control continues after it.
    pub fn close_cleanup(&mut self) {
        if !self.exits.top_is(|e| matches!(e, Entry::Cleanup(_))) { return self.exits.fail("close_cleanup does not match open_cleanup"); }
        let Some(Entry::Cleanup(guard)) = self.exits.entries.pop() else { return };
        let mark = self.mark();
        let (end, ignored, again, failed) = (self.label(), self.label(), self.label(), self.reg());
        self.leave();
        self.jump(end);
        self.bind(guard.abort);
        self.enter(ignored, failed);
        self.run_cleanup(guard.cleanup);
        self.leave();
        if self.function().traits.generator {
            self.jump(again);
            self.bind(ignored);
            let closing = self.reg();
            self.library(closing, Intrinsic::IsClosing, [guard.error]);
            self.branch(closing, false, again);
            self.emit(Op::Throw { value: failed, keeps_frames: true });
        } else {
            self.bind(ignored);
        }
        self.bind(again);
        self.emit(Op::Throw { value: guard.error, keeps_frames: true });
        self.bind(end);
        self.release(mark);
    }

    fn run_cleanup(&mut self, cleanup: Cleanup) {
        self.emit(match cleanup {
            Cleanup::Iterator(iterator) => Op::CloseIterator { iterator, result: None },
            Cleanup::AsyncIterator(iterator) => Op::CloseAsync { iterator },
        });
    }

    /// Start a part after which some code always runs: at its normal end, on errors, and on every way
    /// out. [`Self::begin_last`] ends the part and starts that code. [`Self::end_last`] ends the code
    /// and continues where control was going.
    pub fn open_finally(&mut self) {
        let ending = Ending { kind: self.reg(), value: self.reg() };
        let (handler, at) = (self.label(), self.label());
        self.enter(handler, ending.value);
        self.exits.entries.push(Entry::Guarded(Finally { handler, at, ending, ways: vec![] }));
    }
    pub fn begin_last(&mut self) -> Ending {
        if !self.exits.top_is(|e| matches!(e, Entry::Guarded(_))) {
            self.exits.fail("begin_last does not match open_finally");
            return Ending { kind: 0, value: 0 };
        }
        let Some(Entry::Guarded(finally)) = self.exits.entries.pop() else { return Ending { kind: 0, value: 0 } };
        let ending = finally.ending;
        self.leave();
        self.constant(ending.kind, Const::Num(Ending::NORMAL));
        self.jump(finally.at);
        self.bind(finally.handler);
        self.constant(ending.kind, Const::Num(Ending::FAILED));
        self.bind(finally.at);
        self.exits.entries.push(Entry::Last(finally));
        ending
    }
    pub fn end_last(&mut self) {
        if !self.exits.top_is(|e| matches!(e, Entry::Last(_))) { return self.exits.fail("end_last does not match begin_last"); }
        let Some(Entry::Last(finally)) = self.exits.entries.pop() else { return };
        let Ending { kind, value } = finally.ending;
        let mark = self.mark();
        let (end, expected) = (self.label(), self.reg());
        self.constant(expected, Const::Num(Ending::NORMAL));
        self.emit(Op::BranchCompare { op: Compare::Eq, lhs: kind, rhs: expected, when: true, to: end });
        for (n, way) in finally.ways.iter().enumerate() {
            let other = self.label();
            self.constant(expected, Const::Num((n + 2) as f64));
            self.emit(Op::BranchCompare { op: Compare::Eq, lhs: kind, rhs: expected, when: false, to: other });
            match *way {
                Way::Jump(to) => self.exit(to),
                Way::Return(0) => self.exit_return(Args::none()),
                Way::Return(1) => self.exit_return([value]),
                Way::Return(count) => {
                    let inner = self.mark();
                    let first = self.regs(count);
                    self.emit(Op::Unpack { first, count, src: value, how: Spread::Pad });
                    self.exit_return(Args::run(first, count));
                    self.release(inner);
                }
            }
            self.bind(other);
        }
        self.emit(Op::Throw { value, keeps_frames: true });
        self.bind(end);
        self.release(mark);
    }

    /// Go to a label of [`Self::open_targets`], past everything opened after it.
    pub fn exit(&mut self, to: Label) {
        let target = self.exits.entries.iter().rposition(|e| matches!(e, Entry::Targets(labels) if labels.contains(&to)));
        match target {
            Some(i) => self.leave_to(i + 1, Way::Jump(to), Args::none()),
            None => self.exits.fail(format!("exit to label {to}, which is not open")),
        }
    }
    /// Whether a return here passes nothing: no handler, iterator to close or block that runs last
    /// is open, so the function has nothing left to do once it knows what it returns.
    pub fn returns_plainly(&self) -> bool {
        self.exits.entries.iter().all(|e| matches!(e, Entry::Targets(_) | Entry::Last(_)))
    }

    /// Return, past everything that is open. Open values cannot pass an iterator that is closed or a
    /// block that runs last, because those run code that may replace them: collect them in a list first.
    pub fn exit_return(&mut self, values: impl Into<Args>) {
        let values = values.into();
        self.leave_to(0, Way::Return(values.regs.len()), values);
    }

    /// Leave the entries from `depth` on, innermost first, and go on the way. A block that runs last
    /// stops the walk: its end continues the way.
    fn leave_to(&mut self, depth: usize, way: Way, values: Args) {
        let passes = |e: &Entry| matches!(e, Entry::Cleanup(_) | Entry::Guarded(_));
        if values.open && self.exits.entries[depth..].iter().any(passes) {
            return self.exits.fail("open values cannot be returned past an iterator that is closed or a block that runs last: collect them in a list first");
        }
        for i in (depth..self.exits.entries.len()).rev() {
            let pass = match &mut self.exits.entries[i] {
                Entry::Targets(_) | Entry::Last(_) => continue,
                Entry::Handler => None,
                Entry::Cleanup(guard) => Some(Pass::Close(guard.cleanup.clone())),
                Entry::Guarded(finally) => {
                    let n = finally.ways.iter().position(|w| *w == way).unwrap_or_else(|| {
                        finally.ways.push(way);
                        finally.ways.len() - 1
                    });
                    Some(Pass::Stop { at: finally.at, ending: finally.ending, number: n + 2 })
                }
            };
            self.leave();
            match pass {
                None => {}
                Some(Pass::Close(cleanup)) => self.run_cleanup(cleanup),
                Some(Pass::Stop { at, ending, number }) => {
                    if let Way::Return(count) = way {
                        match count {
                            0 => {}
                            1 => self.copy(ending.value, values.regs[0]),
                            _ => self.emit(Op::New { dst: ending.value, kind: abi::LIST, items: values.regs }),
                        }
                    }
                    self.constant(ending.kind, Const::Num(number as f64));
                    self.jump(at);
                    return;
                }
            }
        }
        match way {
            Way::Jump(to) => self.jump(to),
            Way::Return(_) => self.ret(values),
        }
    }
}
