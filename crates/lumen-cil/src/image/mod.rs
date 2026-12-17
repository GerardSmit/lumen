//! Bytecode images: the methods one run translated, kept so that a later run with the same
//! assemblies starts without translating them again.
//!
//! An [`Item`] is one translated method with everything that is only valid in this process (type,
//! method and field numbers, object constants) pulled out as [`Const`]s and [`Reloc`]s. `item`
//! turns a fresh prototype into an item and an item into a prototype; `file` stores items with
//! those references written by name (assembly and metadata row) and finds them again.
//!
//! An assembly counts only with its content hash, and an entry is used only when its assembly
//! and all the assemblies that one references are the ones it was made from: field offsets and
//! inlined bodies come from them. Whatever an image cannot express is left out and translated
//! again.

mod file;
mod item;

use std::rc::Rc;

use crate::generics::{GenericArgs, Lookup};
use crate::translate::Const;
use crate::types::{FieldId, MethodId, TypeId};

pub(crate) use file::Image;

/// A translated method, or the fact that its shared form cannot be translated.
pub(crate) struct Item {
    /// The method with the IL (the definition, for an instantiation) and its generic context.
    pub method: MethodId,
    pub args: GenericArgs,
    /// `None`: translating in this context fails with `translate::NEEDS_EXACT`.
    pub code: Option<Code>,
}

pub(crate) struct Code {
    /// The prototype in the shared VM's encoding, without its constants and with meaningless
    /// numbers in the words `relocs` covers.
    pub body: Rc<[u8]>,
    /// By constant index.
    pub consts: Vec<Const>,
    pub relocs: Vec<Reloc>,
    /// The types of the catch clauses, in the order `body` has the clauses.
    pub catches: Vec<TypeId>,
}

/// The code word at `pc` is `target`'s number with `flags` or-ed in.
pub(crate) struct Reloc {
    pub pc: u32,
    pub target: Target,
    pub flags: u32,
}

#[derive(Clone, Copy)]
pub(crate) enum Target {
    Type(TypeId),
    Method(MethodId),
    Field(FieldId),
    Lookup(Lookup),
    Literal(crate::objects::Literal),
}

/// What a runtime does with images.
#[derive(Default)]
pub(crate) struct State {
    loaded: Option<Image>,
    /// The methods used so far, while recording.
    recorded: Option<Vec<Item>>,
    /// A recorded method did not come from the loaded image.
    stale: bool,
}
