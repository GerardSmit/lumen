//! What the shared JIT asks about the objects that object literals make.

use super::mem::RECORD_WRITES;
use super::TAG_OBJ;
use crate::bytecode::shared::lang::{field_text, JsLang};
use crate::bytecode::shared::Template;
use crate::value::Value;
use lumen_codegen::ir::AliasClass;
use lumen_vm::bytecode::jit::RecordKind;
use lumen_vm::bytecode::Proto;

/// The objects of a literal, of a prototype that the code that makes them keeps.
pub(crate) struct Literal(pub(crate) *const Template);

impl RecordKind for Literal {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, q: *const u8, k: usize) -> Option<usize> {
        // SAFETY: the shared JIT passes a prototype of this language and keeps the literal's.
        let (q, template) = unsafe { (&*q.cast::<Proto<JsLang>>(), &*self.0) };
        let name = field_text(q, k)?;
        template.keys.iter().position(|key| &**key == name)
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        // SAFETY: as in `field`.
        let keys = |t: &Literal| unsafe { &(*t.0).keys };
        (other as &dyn std::any::Any).downcast_ref::<Literal>().is_some_and(|o| self.0 == o.0 || keys(self) == keys(o))
    }

    fn writes(&self) -> &'static [AliasClass] {
        RECORD_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, values: *const u8, to: *mut u8) {
        let (i, t) = (&mut (*(lang as *mut JsLang)).0, &*self.0);
        let values = std::slice::from_raw_parts(values.cast::<Value>(), t.keys.len());
        *to.cast::<Value>() = i.make_plain_object_templated(&t.props, &t.keys, values.iter().cloned());
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// An array of this many values.
pub(crate) struct List(pub(crate) usize);

impl RecordKind for List {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, _: *const u8, _: usize) -> Option<usize> {
        None
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        (other as &dyn std::any::Any).downcast_ref::<List>().is_some_and(|o| self.0 == o.0)
    }

    fn list(&self) -> bool {
        true
    }

    fn writes(&self) -> &'static [AliasClass] {
        RECORD_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, values: *const u8, to: *mut u8) {
        let i = &mut (*(lang as *mut JsLang)).0;
        *to.cast::<Value>() = crate::ir::runtime::list_of(i, std::slice::from_raw_parts(values.cast(), self.0));
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// Whether work waits that only the ordinary instruction that makes an object gets to.
///
/// # Safety
/// `lang` is the interpreter.
pub(crate) unsafe fn record_busy(lang: *mut u8) -> bool {
    let i = &(*(lang as *mut JsLang)).0;
    i.terminating || lumen_common::buffer::gc_pressure() || (crate::cpuprof::pending() && i.cpu_prof.is_some())
}
