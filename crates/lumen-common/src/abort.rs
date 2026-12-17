//! Why a run was cut short beyond its own budget.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abort {
    None,
    Interrupt,
    Deadline,
    Heap,
}
