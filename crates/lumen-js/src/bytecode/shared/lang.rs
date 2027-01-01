//! `impl Lang for JsLang`: the JS semantics of the shared loop's hooks, and the extension ops.

use std::cell::Cell;

#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{
    CallSpec, ElemSpec, ExtJit, IcFieldSpec, Int32Op, JitMode, JitSpec, PackFns, RcSpec, TagKind, Truth,
};
use lumen_vm::bytecode::{
    ArithOp, CallOther, Callee, Captured, CmpOp, ExtCtx, ExtFlow, FoldUses, FrameEntry, Insn, Lang, MathCall, Moved, NativeCall,
    NativeRet, Thread, VmError,
};

use super::translate::{ext, Data, Mark, BIT_KINDS};
use crate::bytecode::{IcState, UpdKind};
use crate::interpreter::{Abrupt, Interp};
use crate::value::{Gc, Value};

/// The interpreter as the shared loop's language. `repr(transparent)`: a `&mut Interp` is a
/// `&mut JsLang`.
#[repr(transparent)]
pub struct JsLang(pub(crate) Interp);

pub(crate) type JsThread = Thread<JsLang>;

/// A text with the parts it was joined of, which it keeps. The first ones are next to it, so that few
/// parts take one look at memory.
pub(crate) struct KeptText {
    parts: [crate::value::PackedValue; KeptText::NEAR],
    more: Box<[crate::value::PackedValue]>,
    text: crate::lstr::LStr,
}

#[cfg(feature = "jit")]
impl KeptText {
    fn new(parts: &[crate::value::PackedValue], text: crate::lstr::LStr) -> KeptText {
        let kept = |p: &crate::value::PackedValue| crate::value::PackedValue::pack(p.unpack());
        let near = std::array::from_fn(|k| parts.get(k).map_or_else(|| crate::value::PackedValue::pack(Value::Empty), kept));
        KeptText { parts: near, more: parts.iter().skip(Self::NEAR).map(kept).collect(), text }
    }

    /// Whether it is joined of `parts`. No part is the empty value.
    #[inline]
    fn is_of(&self, parts: &[crate::value::PackedValue]) -> bool {
        let same = |(x, y): (&crate::value::PackedValue, &crate::value::PackedValue)| x.bits() == y.bits();
        let near = parts.len().min(Self::NEAR);
        self.more.len() == parts.len() - near
            && self.parts.iter().zip(parts).all(same)
            && (near == Self::NEAR || self.parts[near].bits() == crate::value::PackedValue::pack(Value::Empty).bits())
            && self.more.iter().zip(&parts[near..]).all(same)
    }
}

impl KeptText {
    const NEAR: usize = 4;
}

/// A call: its place in the function's code, and that code.
type CallSite = Option<(usize, *const crate::bytecode::Chunk)>;

impl JsLang {
    #[inline(always)]
    pub(crate) fn of(i: &mut Interp) -> &mut JsLang {
        // SAFETY: `repr(transparent)` over `Interp`.
        unsafe { &mut *(i as *mut Interp as *mut JsLang) }
    }

    /// The call the innermost frame of `th` is at, noted as the current one for error stacks.
    #[inline(always)]
    fn call_site(&mut self, th: &JsThread) -> CallSite {
        let site = th.frames().next().and_then(|f| Some((f.proto.data.call_site(f.pc.checked_sub(1)?)?, f.proto.data.chunk)));
        if let Some((jpc, _)) = site {
            self.0.cur_site = crate::interpreter::frames::SITE_PC | jpc as u32;
        }
        site
    }

    /// The call `run` of a native, telling `th` of the callbacks it made.
    #[inline]
    fn with_callbacks<R>(&mut self, th: &mut JsThread, run: impl FnOnce(&mut Self, &mut JsThread) -> R) -> R {
        let outer = std::mem::take(&mut self.0.vm_shared.callbacks);
        #[cfg(feature = "compiler")]
        {
            self.0.vm_shared.walked = None;
        }
        let result = run(self, th);
        let turns = std::mem::replace(&mut self.0.vm_shared.callbacks, outer);
        if turns != 0 {
            th.native_looped(turns);
            #[cfg(all(feature = "jit", feature = "compiler"))]
            if let Some((walk, callback)) = self.0.vm_shared.walked.take() {
                if let Some(c) = callback.as_obj().and_then(super::direct_closure) {
                    th.note_stand_in(&walk, &c.proto);
                }
            }
        }
        result
    }

    /// The exception for the call at `site` of `callee` that ended with `e`.
    fn call_failed(&mut self, site: CallSite, callee: &Value, e: Abrupt) -> Value {
        let e = match site {
            // SAFETY: the chunk owns the running prototype.
            Some((jpc, chunk)) => crate::bytecode::call_error(&mut self.0, unsafe { &*chunk }, jpc, callee, e),
            None => e,
        };
        self.abrupt(e)
    }

    /// The thrown value of `a`; a non-throw completion is parked in the state and travels as
    /// the uncatchable `Empty`.
    #[cold]
    pub(crate) fn abrupt(&mut self, a: Abrupt) -> Value {
        match a {
            Abrupt::Throw(v) => v,
            other => {
                self.0.vm_shared.abrupt = Some(other);
                Value::Empty
            }
        }
    }

    pub(crate) fn lift<T>(&mut self, r: Result<T, Abrupt>) -> Result<T, Value> {
        r.map_err(|a| self.abrupt(a))
    }

    /// The chunk name of a field key constant (see `translate::T::name_key`).
    pub(crate) fn field_name(&self, key: &Value) -> std::rc::Rc<str> {
        match key {
            Value::Num(n) => {
                let f = self.0.vm_shared.frames.last().expect("a JS frame runs");
                // SAFETY: as in `field_text`.
                unsafe { &*f.chunk }.names[*n as usize].clone()
            }
            _ => self.field_text(key).into(),
        }
    }

    /// [`Lang::get_field_fast`] past the first way of the cache.
    #[inline(never)]
    fn other_field(&mut self, o: &crate::value::Gc, name: &Value, ic: &Cell<IcState>) -> Option<Value> {
        let name = self.field_text(name);
        if name == "length" {
            let found = self.0.plain_length(o).or_else(|| {
                // The next read finds it there.
                crate::builtins::typedarray::win_fill(&mut self.0, o).then(|| self.0.plain_length(o))?
            });
            if found.is_some() {
                return found;
            }
        // Of others the site finds the getter.
        } else if let Some(v) = o.try_borrow().is_ok_and(|b| b.props.shape() != crate::value::VIEW_SHAPE).then(|| self.0.view_field(o, &name)).flatten() {
            return Some(v);
        }
        if ic.get().depth == crate::bytecode::IC_EMPTY {
            return None;
        }
        self.0.try_ic_get(o, name, ic)
    }

    /// What such a primitive value inherits from.
    fn primitive_proto(&self, v: &Value) -> Option<&Gc> {
        Some(match v {
            Value::Str(_) => &self.0.string_proto,
            Value::Num(_) => &self.0.number_proto,
            Value::Bool(_) => &self.0.boolean_proto,
            Value::Sym(_) => &self.0.symbol_proto,
            Value::BigInt(_) => self.0.extra_protos.get("BigInt")?,
            _ => return None,
        })
    }

    /// The built-in getter that a site found on the prototype of the primitive `v`.
    fn primitive_getter(&self, v: &Value, ic: &Cell<IcState>) -> Option<(Value, crate::value::NativeFn)> {
        let getter = self.0.try_ic_getter(self.primitive_proto(v)?, ic)?;
        let f = self.0.leaf_native(&getter)?;
        Some((getter, f))
    }

    /// The field `name` of a primitive where it is data: a text's own length, or what the
    /// prototype of such values has.
    fn primitive_field(&mut self, v: &Value, name: &str, ic: &Cell<IcState>) -> Option<Value> {
        if let (Value::Str(s), "length") = (v, name) {
            return Some(Value::Num(self.0.str_len(s) as f64));
        }
        let proto = self.primitive_proto(v)?;
        // Index keys are of the text itself.
        if name.as_bytes().first().is_none_or(u8::is_ascii_digit) {
            return None;
        }
        self.0.try_ic_get(proto, name, ic).or_else(|| kept_value(leaf_data(proto, |props| props.get(name))))
    }

    /// [`JsLang::join_short`], which gives the same text again for parts that it often gets. Two texts
    /// that are too long for that may have any length.
    #[cfg(feature = "jit")]
    pub(crate) fn joined_often(&mut self, parts: &[crate::value::PackedValue]) -> Option<crate::lstr::LStr> {
        const KEPT: usize = 64;
        if let [a, b] = parts {
            if let (Value::Str(a), Value::Str(b)) = (&*a.get(), &*b.get()) {
                if (KEPT + 1..=crate::interpreter::MAX_STR_LEN).contains(&(a.len() + b.len())) {
                    return crate::lstr::LStr::concat_all(&[a, b]);
                }
            }
        }
        let i = &mut self.0;
        let word = parts.iter().fold(0u64, |h, p| (h.rotate_left(23) ^ p.bits()).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        if let Some(kept) = i.joined_texts.get(word).filter(|kept| kept.is_of(parts)) {
            return Some(kept.text.clone());
        }
        let text = self.join_short(parts.iter().map(crate::value::PackedValue::get))?;
        let i = &mut self.0;
        if text.len() <= KEPT && i.joined_again.again(word) {
            i.joined_texts.put(word, KeptText::new(parts, text.clone()));
        }
        Some(text)
    }

    /// The text of strings and numbers one after another when it is short.
    pub(crate) fn join_short<V: std::ops::Deref<Target = Value>>(&mut self, parts: impl Iterator<Item = V>) -> Option<crate::lstr::LStr> {
        const MOST: usize = 256;
        let mut out = lumen_common::short_bytes::ShortBytes::<MOST>::default();
        let mut put = |text: &[u8]| {
            // The second half of a pair joins the first in one character. Alone it is one of the last plane.
            if !out.is_empty() && text.first() == Some(&0xF4) {
                return None;
            }
            out.push(text)
        };
        for v in parts {
            match &*v {
                Value::Str(s) if s.len() <= MOST => put(s.as_str().as_bytes())?,
                Value::Num(n) => match lumen_common::float::IntegerBuffer::default().exact(*n) {
                    Some(text) => put(text.as_bytes())?,
                    None => self.0.with_number(*n, |text| put(text.as_bytes()))?,
                },
                Value::Bool(b) => put(if *b { b"true" } else { b"false" })?,
                Value::Undefined => put(b"undefined")?,
                Value::Null => put(b"null")?,
                _ => return None,
            }
        }
        // SAFETY: texts one after another are text.
        Some(crate::lstr::LStr::from(unsafe { std::str::from_utf8_unchecked(out.as_bytes()) }))
    }

    /// A field key is a name index of the frame's chunk, or the text itself in code that Lumen IR wrote.
    #[inline(always)]
    fn field_text<'a>(&self, key: &'a Value) -> &'a str {
        match key {
            Value::Num(n) => {
                let chunk: *const crate::bytecode::Chunk = self.0.vm_shared.running().0;
                // SAFETY: the chunk is alive while the function runs, and its names never change.
                unsafe { &(&*chunk).names[*n as usize] }
            }
            Value::Str(s) => s.as_str(),
            _ => unreachable!("field keys are name indices or text"),
        }
    }
}

fn binary_name(op: ArithOp) -> &'static str {
    match op {
        ArithOp::Add => "+",
        ArithOp::Sub => "-",
        ArithOp::Mul => "*",
        ArithOp::Div => "/",
        ArithOp::Mod => "%",
        ArithOp::IDiv => "//",
        ArithOp::Pow => "**",
    }
}

fn cmp_name(op: CmpOp) -> &'static str {
    match op {
        CmpOp::Eq => "===",
        CmpOp::Ne => "!==",
        CmpOp::Lt => "<",
        CmpOp::Le => "<=",
        CmpOp::Gt => ">",
        CmpOp::Ge => ">=",
    }
}

/// `===` (never calls back).
#[inline]
pub(crate) fn strict_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) | (Value::Empty, Value::Empty) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Num(x), Value::Num(y)) => x == y,
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Sym(x), Value::Sym(y)) => x.id == y.id,
        (Value::Obj(x), Value::Obj(y)) => crate::value::Gc::ptr_eq(x, y),
        _ => false,
    }
}

/// The tag of the last kind of value that holds no handle.
const LAST_PLAIN: u8 = 4;
/// The tag of the first kind of handle with a [`count`], a text. The one of an object is behind it, and
/// those of the other handles are before it.
const FIRST_COUNTED: u8 = 10;

/// The tag of `v`, by which a test of a group of kinds is one comparison instead of a jump by kind.
#[inline(always)]
fn tag(v: &Value) -> u8 {
    let p = std::ptr::from_ref(v);
    // SAFETY: a value starts with its tag, a word of its own on 64-bit hosts (see [`Value`]).
    unsafe { if cfg!(target_pointer_width = "64") { *p.cast::<u64>() as u8 } else { *p.cast::<u8>() } }
}

/// The strong count of an object or a string.
///
/// # Safety
/// `v` is one of them.
#[inline(always)]
unsafe fn count(v: &Value) -> &Cell<u32> {
    const { assert!(crate::value::ObjCell::STRONG_OFFSET == 0 && lumen_vm::string::STRONG_OFFSET == 0) };
    &**std::ptr::from_ref(v).cast::<u8>().add(lumen_vm::value::VALUE_PAYLOAD_OFFSET).cast::<*const Cell<u32>>()
}

/// [`Lang::truthy`] of what is no boolean, nullish value or object.
#[inline(always)]
fn other_truthy(v: &Value) -> Option<bool> {
    Some(match v {
        Value::Num(n) => *n != 0.0 && !n.is_nan(),
        Value::Str(s) => !s.is_empty(),
        Value::Sym(_) => true,
        _ => return None,
    })
}

/// The number that the primitive value `v` counts as (see `Lang::counts_as`).
fn plain_number(v: &Value, adds: bool) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Null => Some(0.0),
        Value::Undefined => Some(f64::NAN),
        // An addition joins it.
        Value::Str(s) if !adds => Some(crate::eval::parse_number(s)),
        _ => None,
    }
}

impl Lang for JsLang {
    type Value = Value;
    type Ic = IcState;
    #[cfg(feature = "jit")]
    type JitView = super::emit::layout::View;
    #[cfg(not(feature = "jit"))]
    type JitView = ();
    #[cfg(feature = "jit")]
    type JitLook = super::emit::layout::Look;
    #[cfg(not(feature = "jit"))]
    type JitLook = ();
    type ProtoData = Data;

    // `===`: undefined, null and the mark of what is not there are units, booleans, numbers and objects compare by payload,
    // and no two values of different tags are equal. Strings are equal when they are the same
    // handle and unequal when their lengths differ; the rest of them, BigInts and symbols compare
    // by content: the helper's.
    #[cfg(feature = "jit")]
    const JIT_EQ: Option<lumen_vm::bytecode::jit::EqSpec> = Some(lumen_vm::bytecode::jit::EqSpec {
        identity: 1 << 3 | 1 << 4 | 1 << super::emit::TAG_OBJ,
        unit: 1 << 0 | 1 << 1 | 1 << 2,
        distinct: 0xf1f,
        sized: Some(lumen_vm::bytecode::jit::SizedEq {
            tags: 1 << super::emit::TAG_STR,
            len: crate::lstr::LSTR_LEN_OFFSET as i32,
            hash: Some((lumen_vm::string::HASH_OFFSET as i32, lumen_vm::string::HASH_MIN)),
            hash_of: Some(lumen_vm::string::raw_hash),
            eq: Some(lumen_vm::string::raw_eq),
        }),
    });

    const DYNAMIC_NUMBER_PARAMS: bool = true;
    #[cfg(feature = "jit")]
    const JIT: Option<JitSpec> = Some(JitSpec {
        num_tag: 4,
        nil_tag: 0,
        null_tag: Some(2),
        // Undefined, Empty, Null, Bool, Num, and three tags that no value has.
        trivial: 0xff,
        truth: &[
            Truth::False,
            Truth::False,
            Truth::False,
            Truth::Bool,
            Truth::NonzeroNotNan,
            Truth::Slow,
            Truth::Slow,
            Truth::Slow,
            Truth::Slow,
            Truth::True,
            Truth::Len(crate::lstr::LSTR_LEN_OFFSET as i32),
            // The [[IsHTMLDDA]] objects are never `ic_plain`.
            Truth::Flag(
                (crate::value::GC_VALUE_OFFSET + std::mem::offset_of!(crate::value::Object, ic_plain)) as i32,
                &super::HTML_DDA,
            ),
        ],
        kinds: {
            use lumen_vm::kind::*;
            &[
                TagKind::Is(ON_NIL),
                TagKind::Is(ON_NIL),
                TagKind::Is(ON_NULL),
                TagKind::Is(ON_BOOL),
                TagKind::Is(ON_NUMBER),
                // Three tags that no value has.
                TagKind::Is(ON_NIL),
                TagKind::Is(ON_NIL),
                TagKind::Is(ON_NIL),
                TagKind::Is(ON_BIGINT),
                TagKind::Is(ON_SYMBOL),
                TagKind::Is(ON_TEXT),
                TagKind::Byte {
                    at: (crate::value::GC_VALUE_OFFSET + std::mem::offset_of!(crate::value::Object, call)) as i32,
                    kinds: &crate::value::OBJECT_KINDS,
                    odd: Some((&super::HTML_DDA, ON_NIL)),
                },
            ]
        },
        ieee: &[ArithOp::Add, ArithOp::Sub, ArithOp::Mul, ArithOp::Div],
        // Strings (`StrCore`) and objects (`Gc`) count in a saturating `u32` at the start of
        // their allocation. So do symbols and BigInts, as far as this can tell: they are `Rc`s,
        // whose count of owners is a little-endian `usize` there that never needs its upper half.
        rc: Some(RcSpec {
            tags: 0xf00,
            offset: 0,
            wide: false,
            sticky: true,
            quiet: true,
        }),
        // A cell is an object whose `Callable` is `Cell`, holding one NaN-boxed word.
        cell: Some(lumen_vm::bytecode::jit::CellSpec {
            tag: super::emit::TAG_OBJ,
            offset: cell_offset,
            packed: Some(PackFns::direct::<crate::value::JsPack>()),
            kind: Some(cell_kind),
            kind_class: super::emit::layout::HEADERS,
            class: super::emit::layout::CELLS,
            relied: Some(super::emit::layout::borrow_offset),
        }),
        call: Some(CallSpec {
            tag: super::emit::TAG_OBJ,
            kind: None,
            closure: || 0,
        }),
        int_tag: None,
        num_ints: true,
        int_div: None,
        float_mod: Some(lumen_vm::bytecode::jit::FloatMod::Fmod),
        vector: None,
    });

    #[cfg(feature = "jit")]
    fn jit_mode(&self) -> JitMode {
        self.0.shared_jit_mode()
    }

    const CALL_RECEIVER: bool = true;
    #[cfg(feature = "jit")]
    const KIND_FEEDBACK: bool = true;
    // Variables that other code may write (closures, a mapped `arguments`) live in cells: only
    // the instruction itself writes the registers of a frame, and a throw its handler's.
    #[cfg(feature = "jit")]
    const JIT_FACTS: bool = true;
    #[cfg(feature = "jit")]
    fn jit_outside_writes(&self, p: &lumen_vm::bytecode::Proto<Self>) -> Vec<u8> {
        p.insns().filter(|(_, i)| i.op() == Some(lumen_vm::bytecode::Op::PushHandler)).map(|(_, i)| i.a() as u8).collect()
    }

    // The fast hooks are the interpreter's cache hits: they run no code.
    #[cfg(feature = "jit")]
    const JIT_FAST_HOOKS: bool = true;

    #[cfg(feature = "jit")]
    fn jit_ext_reads(_: &lumen_vm::bytecode::Proto<Self>, insn: &Insn) -> Option<[(u8, u8); 2]> {
        const NONE: (u8, u8) = (0, 0);
        let (b, c) = (insn.b() as u8, insn.c() as u8);
        Some(match insn.opcode() {
            ext::LOOSE_EQ | ext::LOOSE_NE => [(b, 1), (c, 1)],
            op if (ext::BIT..ext::BIT_END).contains(&op) => [(b, 1), (c, 1)],
            ext::NEW_PREP => [(insn.a() as u8, b.saturating_add(1)), NONE],
            op if (ext::IR..ext::IR_END).contains(&op) => return crate::ir::runtime::jit_reads(insn),
            _ => return None,
        })
    }

    #[cfg(feature = "jit")]
    fn jit_ext_sets(insn: &Insn) -> Option<(u8, u8)> {
        match insn.opcode() {
            // One that made the object itself goes on past the call, whose window this is.
            ext::NEW_PREP => Some((insn.a() as u8, (insn.b() as u8).saturating_add(2))),
            op if (ext::IR..ext::IR_END).contains(&op) => crate::ir::runtime::jit_sets(insn),
            _ => None,
        }
    }

    fn ext_raises(insn: &Insn) -> bool {
        (ext::IR..ext::IR_END).contains(&insn.opcode()) && crate::ir::runtime::raises(insn.opcode())
    }

    #[cfg(feature = "jit")]
    fn jit_own_key(p: &lumen_vm::bytecode::Proto<Self>, insn: &Insn) -> Option<(u8, usize)> {
        crate::ir::runtime::own_key(p, insn)
    }

    #[cfg(feature = "jit")]
    fn jit_leaf_writes(insn: &Insn) -> Option<&'static [lumen_codegen::ir::AliasClass]> {
        (ext::IR..ext::IR_END).contains(&insn.opcode()).then(|| super::emit::records::leaf_writes(insn)).flatten()
    }

    #[cfg(feature = "jit")]
    fn jit_record(
        p: &lumen_vm::bytecode::Proto<Self>, _: usize, insn: &Insn, _: Option<&lumen_vm::bytecode::jit::Pin>,
    ) -> Option<lumen_vm::bytecode::jit::RecordMake<Self>> {
        ((ext::IR..ext::IR_END).contains(&insn.opcode())).then(|| crate::ir::runtime::jit_record(p, insn)).flatten()
    }

    #[cfg(feature = "jit")]
    fn jit_moving_leaf(insn: &Insn) -> Option<lumen_vm::bytecode::jit::MovingLeaf> {
        use crate::ir::runtime::{code, list_moving, new_record_moving};
        match insn.opcode() {
            code::NEW_RECORD => Some(new_record_moving),
            code::NEW_LIST => Some(list_moving),
            _ => None,
        }
    }

    #[cfg(feature = "jit")]
    const JIT_LEN: Option<lumen_vm::bytecode::jit::WordFn> = Some(crate::builtins::collections::LENGTH);

    #[cfg(feature = "jit")]
    fn jit_ext_words(insn: &Insn) -> Option<lumen_vm::bytecode::jit::ExtWords> {
        ((ext::IR..ext::IR_END).contains(&insn.opcode())).then(|| crate::ir::runtime::jit_words(insn)).flatten()
    }

    #[cfg(feature = "jit")]
    fn jit_ext_maker(insn: &Insn) -> Option<lumen_vm::bytecode::jit::ExtMaker> {
        let make = || lumen_vm::bytecode::jit::ExtMaker { by: insn.a() as u8, count: insn.b() as u8, next: insn.aux2 as usize };
        (insn.opcode() == ext::NEW_PREP && insn.a() + insn.b() < 256).then(make)
    }

    #[cfg(feature = "jit")]
    fn word_make(&self, f: &Value) -> Option<lumen_vm::bytecode::jit::WordFn> {
        let Value::Obj(o) = f else { return None };
        let b = o.try_borrow().ok()?;
        let crate::value::Callable::Native(f) = &b.call else { return None };
        crate::builtins::quick::make_fn(*f)
    }

    #[cfg(feature = "jit")]
    #[inline(always)]
    fn compares(insn: &Insn) -> Option<(usize, usize)> {
        matches!(insn.opcode(), ext::LOOSE_EQ | ext::LOOSE_NE).then(|| (insn.b(), insn.c()))
    }

    #[cfg(feature = "jit")]
    fn jit_ext(insn: &Insn) -> ExtJit {
        let (a, b, c) = (insn.a() as u8, insn.b() as u8, insn.c() as u8);
        match insn.opcode() {
            ext::NEW_PREP => ExtJit::LeafBranch {
                writes: match b as u16 + 2 {
                    0 => None,
                    n => Some((a, n.min(255 - a as u16) as u8)),
                },
                leaf: super::ext::new_leaf,
                branch: insn.aux2 as usize,
                idle: None,
            },
            ext::LOOSE_EQ | ext::LOOSE_NE => {
                const BIT: fn(u8) -> u64 = |t| 1 << t;
                // Value tags: Bool, Num, Sym, Obj compare by payload; Undefined and Null alike,
                // and also an [[IsHTMLDDA]] object once one exists.
                ExtJit::Equal {
                    dst: a,
                    x: b,
                    y: c,
                    negate: insn.opcode() == ext::LOOSE_NE,
                    identity: BIT(3) | BIT(4) | BIT(9) | BIT(super::emit::TAG_OBJ),
                    alike: BIT(0) | BIT(2),
                    loose: Some(&super::HTML_DDA),
                }
            }
            op if (ext::BIT..ext::BIT_END).contains(&op) => {
                const OPS: [Int32Op; 6] = [Int32Op::And, Int32Op::Or, Int32Op::Xor, Int32Op::Shl, Int32Op::Shr, Int32Op::UShr];
                ExtJit::Int32 { op: OPS[(op - ext::BIT) as usize], dst: a, x: b, y: c }
            }
            op if (ext::IR..ext::IR_END).contains(&op) => crate::ir::runtime::jit(insn),
            _ => ExtJit::Deopt,
        }
    }

    #[inline(always)]
    fn num(v: &Value) -> Option<f64> {
        match v {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }
    #[inline(always)]
    fn from_num(n: f64) -> Value {
        // One full-width store, like every other value (see `value_from_words`).
        // SAFETY: tag 4 with the bits at 8 is `Value::Num`.
        unsafe { crate::value::value_from_words(4, n.to_bits()) }
    }
    #[inline(always)]
    fn from_bool(b: bool) -> Value {
        // SAFETY: tag 3 with the bool in bit 8 is `Value::Bool`.
        unsafe { crate::value::value_from_words(3 | (b as u64) << 8, 0) }
    }
    #[inline(always)]
    fn trivial(v: &Value) -> bool {
        matches!(v, Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_))
    }
    #[inline(always)]
    fn loose(v: &Value) -> bool {
        let t = tag(v);
        t <= LAST_PLAIN || t >= FIRST_COUNTED && {
            // SAFETY: these are the tags of counted handles.
            let n = unsafe { count(v) }.get();
            // Any count but the last two and the sticky one is, whatever the handle is to.
            n.wrapping_sub(3) < lumen_vm::heap::STRONG_STICKY - 3
                || n == 2 && !matches!(v, Value::Obj(o) if !o.is_loose())
        }
    }
    #[inline(always)]
    fn give_back(v: &Value) {
        if tag(v) > LAST_PLAIN {
            // SAFETY: a loose value above the plain ones is a counted handle.
            let c = unsafe { count(v) };
            c.set(c.get() - 1);
        }
    }
    #[inline(always)]
    fn share(v: &Value) -> bool {
        let t = tag(v);
        if t > LAST_PLAIN {
            if t < FIRST_COUNTED {
                return false;
            }
            // SAFETY: as in `loose`.
            let c = unsafe { count(v) };
            c.set(c.get() + (c.get() != lumen_vm::heap::STRONG_STICKY) as u32);
        }
        true
    }
    #[inline(always)]
    fn is_nil(v: &Value) -> bool {
        matches!(v, Value::Undefined)
    }
    #[inline(always)]
    fn is_null(v: &Value) -> bool {
        matches!(v, Value::Null)
    }
    #[inline(always)]
    fn asks(position: &Value) -> bool {
        crate::ir::runtime::asked(position)
    }
    #[cfg(feature = "jit")]
    #[inline]
    fn resumes_body(position: &Value) -> bool {
        crate::builtins::resumes_generator(position)
    }
    #[cfg(feature = "jit")]
    fn jit_suspension(&self, p: &lumen_vm::bytecode::Proto<Self>) -> Option<(lumen_vm::bytecode::jit::Suspension, Value)> {
        super::suspended::plan(&self.0, p)
    }
    #[cfg(feature = "jit")]
    fn take_parked(&mut self) -> Option<(usize, Vec<Value>)> {
        self.0.vm_shared.parked.take()
    }
    #[inline(always)]
    fn next_value_fast(&mut self, iterator: &Value, position: &mut Value) -> Option<Option<Value>> {
        crate::ir::runtime::next_fast(&mut self.0, iterator, position)
    }
    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn next_words(&mut self, iterator: u64, position: u64) -> Option<(Option<u64>, u64)> {
        use crate::value::{Gc, PackedValue, PACK_OBJ};
        let word = |v: PackedValue| std::mem::ManuallyDrop::new(v).bits();
        // SAFETY: the words are kept for as long as this runs.
        let [iterator, next] = [iterator, position].map(|w| std::mem::ManuallyDrop::new(unsafe { PackedValue::from_bits(w) }));
        // SAFETY: the tag is that of objects.
        let (over, by) = unsafe { (iterator.handle::<Gc>(PACK_OBJ)?, next.handle::<Gc>(PACK_OBJ)?) };
        Some(match crate::builtins::quick_step(&mut self.0, &by, &over)? {
            Some(value) => (Some(word(PackedValue::pack(value))), word((*next).clone())),
            None => (None, word(PackedValue::pack(Value::Bool(true)))),
        })
    }
    fn next_value(&mut self, th: &mut JsThread, at: usize) -> Result<Option<Value>, Value> {
        crate::ir::runtime::step(self, th, at)
    }
    #[inline(always)]
    fn arith_num(op: ArithOp, a: f64, b: f64) -> Option<f64> {
        Some(match op {
            ArithOp::Add => a + b,
            ArithOp::Sub => a - b,
            ArithOp::Mul => a * b,
            ArithOp::Div => a / b,
            ArithOp::Mod => crate::eval::js_mod(a, b),
            ArithOp::Pow => lumen_common::ecma_math::pow(a, b, f64::powf),
            ArithOp::IDiv => (a / b).floor(),
        })
    }

    fn add_borrowed(
        p: &lumen_vm::bytecode::Proto<Self>,
        after: usize,
        a: &Value,
        b: &Value,
    ) -> Option<Value> {
        let joined = match (a, b) {
            (Value::Str(x), Value::Str(y)) if x.len() + y.len() <= crate::interpreter::MAX_STR_LEN => {
                crate::lstr::LStr::concat_all(&[x, y])
            }
            // The bytecode for ++ and unary numeric conversion also
            // uses Add. Those sites must first coerce a string to a number.
            (Value::Str(s), Value::Num(n)) if p.data.mark(after).is_none() => s.concat_integer(*n, true),
            (Value::Num(n), Value::Str(s)) if p.data.mark(after).is_none() => s.concat_integer(*n, false),
            _ => None,
        };
        joined.map(Value::Str)
    }

    #[cfg(feature = "jit")]
    const JIT_ADD_QUICK: bool = true;

    #[cfg(feature = "jit")]
    #[inline]
    fn add_quick(&mut self, p: &lumen_vm::bytecode::Proto<Self>, after: usize, a: &Value, b: &Value) -> Option<Value> {
        use crate::value::PackedValue;
        match (a, b) {
            (Value::Str(_), Value::Str(_)) => {}
            // (See [`Self::add_borrowed`].)
            (Value::Str(_), Value::Num(_)) | (Value::Num(_), Value::Str(_)) if p.data.mark(after).is_none() => {}
            _ => return None,
        }
        // SAFETY: the words are not released, so both stay the values' own.
        let words = std::mem::ManuallyDrop::new([a, b].map(|v| PackedValue::pack(unsafe { std::ptr::read(v) })));
        match self.joined_often(&*words) {
            Some(text) => Some(Value::Str(text)),
            None => Self::add_borrowed(p, after, a, b),
        }
    }

    fn arith_slow(&mut self, th: &mut JsThread, op: ArithOp, a: Value, b: Value) -> Result<Value, Value> {
        let mark = th.frames().next().and_then(|f| f.proto.data.mark(f.pc));
        if let Some(m) = mark {
            let kind = match m {
                Mark::Inc => UpdKind::PreInc,
                Mark::Dec => UpdKind::PreDec,
                Mark::Same => UpdKind::PostInc,
            };
            let r = crate::bytecode::step_value(&mut self.0, kind, a, |_, _| Ok(()));
            return self.lift(r).map(|v| v.unwrap_or_default());
        }
        if op == ArithOp::Add {
            let joined = match (&a, &b) {
                (Value::Str(s), Value::Num(n)) => crate::lstr::LStr::concat_all(&[s, &self.0.number_text(*n)]),
                (Value::Num(n), Value::Str(s)) => crate::lstr::LStr::concat_all(&[&self.0.number_text(*n), s]),
                _ => None,
            };
            if let Some(s) = joined.filter(|s| s.len() <= crate::interpreter::MAX_STR_LEN) {
                return Ok(Value::Str(s));
            }
        }
        let r = self.0.binary(binary_name(op), a, b);
        self.lift(r)
    }

    const COUNTS: bool = true;

    #[inline]
    fn counts_as(&self, v: &Value, adds: bool) -> Option<f64> {
        match v {
            Value::Obj(o) if !adds => crate::builtins::date::counts_as(&self.0, o),
            _ => plain_number(v, adds),
        }
    }

    fn neg_slow(&mut self, _: &mut JsThread, a: Value) -> Result<Value, Value> {
        let r = crate::native_ops::unary(&mut self.0, "-", a);
        self.lift(r)
    }

    #[inline(always)]
    fn same_quick(a: &Value, b: &Value) -> Option<bool> {
        let t = tag(a);
        if t != tag(b) {
            return Some(false);
        }
        if t < 3 {
            return Some(true);
        }
        if t < FIRST_COUNTED {
            return if let (Value::Bool(x), Value::Bool(y)) = (a, b) { Some(x == y) } else { None };
        }
        // SAFETY: as in `loose`.
        let same = unsafe { std::ptr::eq(count(a), count(b)) };
        if same || matches!(a, Value::Obj(_)) { Some(same) } else { None }
    }

    #[inline]
    fn compare_fast(op: CmpOp, a: &Value, b: &Value) -> Option<bool> {
        match op {
            CmpOp::Eq => Some(strict_equals(a, b)),
            CmpOp::Ne => Some(!strict_equals(a, b)),
            _ => {
                if let (Value::Str(a), Value::Str(b)) = (a, b) {
                    return Some(op.holds(crate::jstr::cmp_units(a, b)));
                }
                Some(op.num(plain_number(a, false)?, plain_number(b, false)?))
            }
        }
    }

    fn compare_slow(&mut self, _: &mut JsThread, op: CmpOp, a: Value, b: Value) -> Result<Value, Value> {
        let r = self.0.binary(cmp_name(op), a, b);
        self.lift(r)
    }

    fn compare_truth_slow(&mut self, th: &mut JsThread, op: CmpOp, a: Value, b: Value) -> Result<bool, Value> {
        let v = self.compare_slow(th, op, a, b)?;
        Ok(self.0.to_boolean(&v))
    }

    #[inline]
    fn kind_of(&self, v: &Value) -> u8 {
        use lumen_vm::kind::*;
        match v {
            Value::Undefined | Value::Empty => ON_NIL,
            Value::Null => ON_NULL,
            Value::Bool(_) => ON_BOOL,
            Value::Num(_) => ON_NUMBER,
            Value::BigInt(_) => ON_BIGINT,
            Value::Sym(_) => ON_SYMBOL,
            Value::Str(_) => ON_TEXT,
            Value::Obj(_) if self.0.is_htmldda(v) => ON_NIL,
            Value::Obj(o) if o.borrow().call.is_fn() => ON_FUNCTION,
            Value::Obj(_) => ON_OBJECT,
        }
    }

    #[inline(always)]
    fn truthy(v: &Value) -> Option<bool> {
        if let Value::Bool(b) = v {
            return Some(*b);
        }
        if tag(v) < 3 {
            return Some(false);
        }
        if let Value::Obj(o) = v {
            // The [[IsHTMLDDA]] objects are never `ic_plain`.
            // SAFETY: only reads a flag.
            return unsafe { o.try_borrow_unguarded() }.is_ok_and(|b| b.ic_plain.get()).then_some(true);
        }
        other_truthy(v)
    }

    fn truthy_slow(&mut self, _: &mut JsThread, v: Value) -> Result<bool, Value> {
        Ok(self.0.to_boolean(&v))
    }

    #[inline]
    fn len_fast(&mut self, v: &Value) -> Option<Value> {
        self.0.plain_length(v.as_obj()?)
    }

    fn len_slow(&mut self, _: &mut JsThread, v: Value) -> Result<Value, Value> {
        let r = self.0.get_member(&v, "length");
        self.lift(r)
    }

    fn concat(&mut self, th: &mut JsThread, first: usize, n: usize) -> Result<Value, Value> {
        if let Some(s) = self.join_short((first..first + n).map(|k| th.slot(k))) {
            return Ok(Value::Str(s));
        }
        let mut parts = Vec::with_capacity(n);
        for k in 0..n {
            parts.push(match th.slot(first + k).clone() {
                Value::Str(s) => s,
                other => {
                    let r = self.0.to_string(&other);
                    self.lift(r)?
                }
            });
        }
        if parts.iter().map(|p| p.len()).sum::<usize>() > crate::interpreter::MAX_STR_LEN {
            let e = self.0.throw("RangeError", "Invalid string length");
            return Err(self.abrupt(e));
        }
        Ok(Value::Str(join_all(&parts)))
    }

    #[inline(always)]
    fn index_quick(&self, obj: &Value, key: &Value) -> Option<Value> {
        let (Value::Obj(o), Value::Num(n)) = (obj, key) else { return None };
        self.0.packed_hit(o, *n)
    }

    #[inline(always)]
    fn view_quick(&self, obj: &Value, key: &Value) -> Option<(Value, u8)> {
        let (Value::Obj(o), Value::Num(n)) = (obj, key) else { return None };
        let (v, code) = crate::builtins::typedarray::win_quick(o, *n)?;
        Some((Value::Num(v), code))
    }

    #[inline]
    fn get_index_fast(&mut self, obj: &Value, key: &Value) -> Option<Value> {
        match (obj, key) {
            (Value::Obj(o), Value::Num(n)) => match self.0.elem_hit(o, *n) {
                Some(v) => Some(v),
                None => self.0.fast_get_elem(o, *n).or_else(|| {
                    let k = crate::eval::array_index(*n)?;
                    kept_value(leaf_data(o, |props| props.find_index(k)))
                }),
            },
            (Value::Str(s), Value::Num(n)) => {
                crate::bytecode::str_index_fast(s, *n).or_else(|| crate::bytecode::str_index_units(&mut self.0, s, *n))
            }
            (Value::Obj(o), Value::Str(k)) => self.0.fast_get_str(o, k),
            (Value::Obj(o), Value::Sym(k)) => self.0.find_symbol(o, k, |p| p.value()).map(Option::unwrap_or_default),
            _ => None,
        }
    }

    fn get_index_slow(&mut self, _: &mut JsThread, obj: Value, key: Value) -> Result<Value, Value> {
        if matches!(obj, Value::Undefined | Value::Null) {
            let msg = self.0.null_read_message(&obj, Some(&key));
            let e = self.0.throw("TypeError", msg);
            return Err(self.abrupt(e));
        }
        let r = self.0.get_elem_slow(&obj, &key);
        self.lift(r)
    }

    #[inline]
    fn set_index_fast(&mut self, obj: &Value, key: &Value, val: &Value) -> bool {
        match (obj, key) {
            (Value::Obj(o), Value::Num(n)) => self.0.fast_set_elem(o, *n, val.clone()).is_ok(),
            (Value::Obj(o), Value::Str(k)) => self.0.fast_set_str(o, k, val.clone()).is_ok(),
            (Value::Obj(o), Value::Sym(k)) => self.0.replace_symbol(o, k, val.clone()).is_ok(),
            _ => false,
        }
    }

    fn set_index_slow(&mut self, _: &mut JsThread, obj: Value, key: Value, val: Value) -> Result<(), Value> {
        let r = self.0.set_elem_slow(&obj, &key, val);
        self.lift(r)
    }

    #[inline(always)]
    fn field_quick(obj: &Value, _: &Value, ic: &Cell<IcState>) -> Option<Value> {
        Interp::ic_data_hit(obj, ic)
    }

    #[inline(always)]
    fn get_field_fast(&mut self, obj: &Value, name: &Value, ic: &Cell<IcState>) -> Option<Value> {
        match obj {
            Value::Obj(o) => Interp::ic_data_hit(obj, ic).or_else(|| self.other_field(o, name, ic)),
            // `get_field_slow` calls the getter.
            Value::Sym(_) | Value::BigInt(_) if ic.get().depth < 0x80 && ic.get().depth & crate::bytecode::IC_GETTER != 0 => None,
            Value::Str(_) | Value::Num(_) | Value::Bool(_) | Value::Sym(_) | Value::BigInt(_) => {
                let name = self.field_text(name);
                self.0.ic_string_proto_hit(name, ic).filter(|_| matches!(obj, Value::Str(_))).or_else(|| self.primitive_field(obj, name, ic))
            }
            _ => None,
        }
    }

    #[cfg_attr(not(feature = "jit"), allow(unused_variables))]
    fn get_field_slow(&mut self, th: &mut JsThread, obj: Value, name: &Value, ic: &Cell<IcState>) -> Result<Value, Value> {
        if let Some((getter, f)) = self.primitive_getter(&obj, ic) {
            let r = self.0.call_native_fast(f, obj, &[]);
            drop(getter);
            return self.lift(r);
        }
        let name = self.field_name(name);
        let getter = obj.as_obj().and_then(|o| self.0.try_ic_getter(o, ic));
        if let Some(getter) = getter {
            if let Some(c) = getter.as_obj().and_then(super::direct_closure) {
                #[cfg(feature = "jit")]
                th.note_callee(c);
                return lumen_vm::bytecode::call1_on(self, th, obj, getter, std::iter::empty());
            }
            if let Some(f) = self.0.leaf_native(&getter) {
                #[cfg(feature = "jit")]
                th.note_native(self, &getter);
                let r = self.0.call_native_fast(f, obj, &[]);
                return self.lift(r);
            }
        }
        let r = self.0.get_prop_ic(&obj, &name, ic);
        self.lift(r)
    }

    #[inline]
    fn set_field_fast(&mut self, obj: &Value, name: &Value, val: &Value, ic: &Cell<IcState>) -> bool {
        match obj {
            Value::Obj(o) => {
                Interp::ic_set_hit(o, val, ic) || {
                    let name = self.field_text(name);
                    self.0.try_ic_set(o, name, val, ic) || (name == "length" && shorten(o, val))
                }
            }
            _ => false,
        }
    }

    #[cfg_attr(not(feature = "jit"), allow(unused_variables))]
    fn set_field_slow(
        &mut self,
        th: &mut JsThread,
        obj: Value,
        name: &Value,
        val: Value,
        ic: &Cell<IcState>,
    ) -> Result<(), Value> {
        let name = self.field_name(name);
        if let Some(o) = obj.as_obj() {
            // What a function has of its own hides what it inherits.
            self.0.materialize_fn(o);
            if let Some(setter) = self.0.try_ic_setter(o, &name, ic) {
                if let Some(c) = setter.as_obj().and_then(super::direct_closure) {
                    #[cfg(feature = "jit")]
                    th.note_callee(c);
                    return lumen_vm::bytecode::call1_on(self, th, obj, setter, std::iter::once(val)).map(drop);
                }
            }
        }
        let r = self.0.set_prop_ic(&obj, &name, val, ic);
        self.lift(r)
    }

    fn define_field_slow(
        &mut self,
        _: &mut JsThread,
        obj: Value,
        name: &Value,
        val: Value,
        _: &Cell<IcState>,
    ) -> Result<(), Value> {
        let name = Value::from_string(self.field_name(name).to_string());
        crate::ir::runtime::define(self, &obj, &name, val, true)
    }

    fn get_global_slow(&mut self, _: &mut JsThread, name: &Value, _: &Cell<IcState>) -> Result<Value, Value> {
        let name = self.field_name(name);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let r = self.0.get_var(&name, &env);
        self.lift(r)
    }

    fn set_global_slow(&mut self, _: &mut JsThread, name: &Value, val: Value, _: &Cell<IcState>) -> Result<(), Value> {
        let name = self.field_name(name);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let r = self.0.assign_var(&name, val, &env);
        self.lift(r)
    }

    // Code that Lumen IR wrote reads and stores globals by the place of their op in its chunk.
    #[inline]
    fn get_global_fast_in(&mut self, cl: &lumen_vm::bytecode::Closure<Self>, name: &Value, ic: &Cell<IcState>) -> Option<Value> {
        let Value::Num(op) = name else { return self.get_global_fast(name, ic) };
        let chunk = cl.proto.data.chunk();
        let (_, c) = chunk.name_op(*op as usize);
        chunk.name_ic_hit(&self.0, self.0.vm_shared.running().1, c)
    }

    fn get_global_slow_in(
        &mut self,
        th: &mut JsThread,
        cl: &lumen_vm::bytecode::Closure<Self>,
        name: &Value,
        ic: &Cell<IcState>,
    ) -> Result<Value, Value> {
        let Value::Num(op) = name else { return self.get_global_slow(th, name, ic) };
        let chunk = cl.proto.data.chunk();
        let (n, c) = chunk.name_op(*op as usize);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let r = chunk.load_name_ic(&mut self.0, &env, n, c);
        self.lift(r)
    }

    #[inline]
    fn set_global_fast_in(
        &mut self,
        cl: &lumen_vm::bytecode::Closure<Self>,
        name: &Value,
        val: &Value,
        _: &Cell<IcState>,
    ) -> bool {
        let Value::Num(op) = name else { return false };
        let chunk = cl.proto.data.chunk();
        let (_, c) = chunk.name_op(*op as usize);
        let Some(f) = self.0.vm_shared.frames.last() else { return false };
        chunk.store_name_hit(&self.0, &f.env, c, val.clone()).is_ok()
    }

    fn set_global_slow_in(
        &mut self,
        th: &mut JsThread,
        cl: &lumen_vm::bytecode::Closure<Self>,
        name: &Value,
        val: Value,
        ic: &Cell<IcState>,
    ) -> Result<(), Value> {
        let Value::Num(op) = name else { return self.set_global_slow(th, name, val, ic) };
        let chunk = cl.proto.data.chunk();
        let (n, c) = chunk.name_op(*op as usize);
        let env = crate::interpreter::Env::clone(&self.0.vm_shared.frames.last().expect("a JS frame runs").env);
        let val = match initialize_binding(&env, chunk.name_text(n), val) {
            Ok(()) => return Ok(()),
            Err(v) => v,
        };
        let r = chunk.store_name_ic(&mut self.0, &env, n, c, val);
        self.lift(r)
    }

    fn new_cell(&mut self, v: Value) -> Value {
        Value::Obj(crate::value::Object::new_cell(v))
    }
    #[inline]
    fn cell_get(cell: &Value) -> Value {
        let Value::Obj(o) = cell else { return Value::Undefined };
        match &o.borrow().call {
            crate::value::Callable::Cell(v) => v.unpack(),
            _ => Value::Undefined,
        }
    }
    #[inline(always)]
    fn cell_quick(cell: &Value) -> Option<Value> {
        let Value::Obj(o) = cell else { return None };
        // SAFETY: only copies the value.
        match unsafe { &o.try_borrow_unguarded().ok()?.call } {
            crate::value::Callable::Cell(v) => Some(v.unpack()),
            _ => None,
        }
    }
    #[inline]
    fn cell_set(cell: &Value, v: Value) {
        if let Value::Obj(o) = cell {
            crate::value::set_cell(o, v);
        }
    }
    fn new_closure(&mut self, mut c: lumen_vm::bytecode::Closure<Self>) -> Value {
        let env = self.0.vm_shared.env();
        let mut captured = Vec::with_capacity(c.upvals.len());
        c.upvals.take(|v| captured.push(v));
        super::function_object(&mut self.0, &c.proto, captured.into_iter(), env)
    }

    #[inline]
    fn new_closure_with(
        &mut self,
        _: &lumen_vm::bytecode::Closure<Self>,
        proto: &std::rc::Rc<lumen_vm::bytecode::Proto<Self>>,
        captured: impl ExactSizeIterator<Item: Captured<Self>>,
    ) -> Value {
        let env = self.0.vm_shared.env();
        super::function_object(&mut self.0, proto, captured.map(Captured::take), env)
    }

    #[inline]
    fn new_closure_by(
        &mut self,
        maker: &Value,
        proto: &std::rc::Rc<lumen_vm::bytecode::Proto<Self>>,
        captured: impl ExactSizeIterator<Item: Captured<Self>>,
    ) -> Value {
        let env = match maker {
            Value::Obj(o) => match &o.borrow().call {
                crate::value::Callable::User(u) => Some(u.env.clone()),
                _ => None,
            },
            _ => None,
        };
        let env = env.unwrap_or_else(|| self.0.vm_shared.env());
        super::function_object(&mut self.0, proto, captured.map(Captured::take), env)
    }

    #[inline]
    fn callee(v: &Value) -> Callee<'_, Self> {
        if let Value::Obj(o) = v {
            if let Some(c) = super::direct_closure(o) {
                return Callee::Closure(c);
            }
            if super::is_shell(o) {
                return Callee::Shell;
            }
        }
        Callee::Other
    }

    fn write_callee(&mut self, f: &Value) -> Result<(), Value> {
        let r = super::ensure_written(&mut self.0, f);
        self.lift(r)
    }

    #[inline]
    fn passes_call(&self, f: &Value) -> Option<lumen_vm::bytecode::PassedCall> {
        use lumen_vm::bytecode::{PassedArgs, PassedCall};
        if let Value::Obj(o) = f {
            if matches!(&o.try_borrow().ok()?.call, crate::value::Callable::Bound(_)) {
                return Some(PassedCall { callee: 0, receiver: 0, args: 1, how: PassedArgs::Held, fills: None });
            }
        }
        self.0.leaf_native(f).and_then(crate::builtins::passed_call)
    }

    fn held_call(&self, f: &Value, to: &mut Vec<Value>) {
        let Value::Obj(o) = f else { return };
        if let crate::value::Callable::Bound(bound) = &o.borrow().call {
            to.extend([Value::Obj(bound.target.clone()), bound.this.clone()]);
            to.extend(bound.args.iter().cloned());
        }
    }

    fn takes_passed(&self, f: &Value) -> bool {
        f.is_callable()
    }

    fn passes_fill(&mut self, callee: &Value, receiver: &Value, target: &Value) -> bool {
        let (Value::Obj(f), Value::Obj(on)) = (callee, receiver) else { return false };
        if on.borrow().proto.is_none() || super::ensure_written(&mut self.0, callee).is_err() || super::direct_closure(f).is_none() {
            return false;
        }
        self.0.constructs(target.clone());
        true
    }

    fn passed_list(&self, list: &Value, optional: bool, to: &mut Vec<Value>) -> bool {
        match list {
            Value::Undefined | Value::Null => optional,
            Value::Obj(list) => self.0.plain_elements(list, to),
            _ => false,
        }
    }

    #[cfg(feature = "jit")]
    #[inline]
    fn call_known(&mut self, th: &mut JsThread, call: NativeCall) -> Option<Result<Value, Value>> {
        if self.0.vm_shared.construct_next {
            return None;
        }
        let f = self.0.leaf_native(th.slot(call.func))?;
        let this = th.slot(call.func - 1).clone();
        let site = self.call_site(th);
        let result = self.with_callbacks(th, |lang, th| lang.0.call_native_fast(f, this, th.args(&call)));
        Some(result.map_err(|e| self.call_failed(site, th.slot(call.func), e)))
    }

    #[cfg(feature = "jit")]
    #[inline(always)]
    unsafe fn call_known_words(&mut self, th: &mut JsThread, given: &[u64]) -> Option<Result<u64, Value>> {
        use crate::builtins::collections::borrowed;
        use std::mem::{ManuallyDrop, MaybeUninit};
        if self.0.vm_shared.construct_next || given.len() > 2 + lumen_vm::bytecode::jit::MOST_WORDS {
            return None;
        }
        let callee = borrowed(given[0]);
        let f = self.0.leaf_native(&callee)?;
        let mut args = [const { MaybeUninit::<ManuallyDrop<Value>>::uninit() }; lumen_vm::bytecode::jit::MOST_WORDS];
        for (arg, &w) in args.iter_mut().zip(&given[2..]) {
            arg.write(borrowed(w));
        }
        // SAFETY: that many were written, and `ManuallyDrop` has the layout of what it holds.
        let args = std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), given.len() - 2);
        let site = self.call_site(th);
        let this = Value::clone(&borrowed(given[1]));
        let result = self.with_callbacks(th, |lang, _| lang.0.call_native_fast(f, this, args));
        Some(match result {
            Ok(v) => Ok(ManuallyDrop::new(crate::value::PackedValue::pack(v)).bits()),
            Err(e) => Err(self.call_failed(site, &callee, e)),
        })
    }

    fn call_other(&mut self, th: &mut JsThread, call: NativeCall) -> Result<CallOther, Value> {
        let callee = th.slot(call.func);
        let this = th.slot(call.func - 1).clone();
        let site = self.call_site(th);
        let leaf = self.0.leaf_native(callee);
        let result = self.with_callbacks(th, |lang, th| {
            // Consult the actual callee on each invocation, including at a JIT call site.
            // The native wrapper knows its argument layouts even for an aliased op.
            #[cfg(feature = "compiler")]
            let (this, stands) = match leaf.and_then(|f| lang.0.op_use(f).body) {
                Some(takes) => lang.stand_in(th, &call, takes, this),
                None => (this, None),
            };
            #[cfg(not(feature = "compiler"))]
            let stands = None;
            let callee = th.slot(call.func);
            if let Some(result) = stands {
                result
            } else if let Some(f) = leaf {
                lang.0.call_native_fast(f, this, th.args(&call))
            } else {
                let awaited = site.is_some() && !lang.0.vm_shared.debug.attached() && awaits_result(th, &call);
                if awaited {
                    lang.0.note_await_call(callee);
                }
                let result = lang.0.call(callee.clone(), this, th.args(&call));
                if awaited {
                    lang.0.clear_await_call();
                }
                result
            }
        });
        let callee = th.slot(call.func);
        // What a call with a list calls is what fails.
        let listed = leaf.is_some_and(|f| f as usize == crate::builtins::nf_call_list as crate::value::NativeFn as usize);
        match result {
            Ok(v) => {
                #[cfg(feature = "jit")]
                if leaf.is_none() && matches!(v, Value::Obj(_)) {
                    super::suspended::note(th, callee);
                }
                th.push(v);
                Ok(CallOther::Return(1))
            }
            Err(e) => Err(self.call_failed(site, if listed { &th.args(&call)[0] } else { callee }, e)),
        }
    }

    const FRAME_HOOKS: bool = true;

    const DIRECT_LEAVES: bool = true;

    #[inline]
    fn direct_leaf(
        &mut self,
        closure: &lumen_vm::bytecode::Closure<Self>,
        callee: &Value,
        args: &[Value],
        budget: lumen_vm::bytecode::CallBudget,
    ) -> Option<(Value, u32)> {
        let i = &mut self.0;
        let data = &closure.proto.data;
        // A normal direct entry first establishes the function flags. The
        // direct callee lookup has already checked realms and reflection.
        let flags = data.fn_flags.get();
        if flags & super::translate::FN_PLAIN == 0
            || i.vm_shared.construct_next || i.vm_shared.debug.attached() || i.cpu_prof.is_some()
            || i.depth + 1 >= i.depth_limit || i.depth >= i.max_depth
        {
            return None;
        }
        #[cfg(feature = "profiler")]
        if i.call_trace.is_some() {
            return None;
        }
        let chunk = data.chunk();
        if chunk.uses_this() {
            return None;
        }
        let params = chunk.n_params.min(chunk.n_slots);
        let depth = (i.depth_limit - i.depth - 1).min(i.max_depth - i.depth);
        let budget = budget.limit(i.leaf_ticks_left(), depth);
        let result = lumen_vm::bytecode::NumericLeaf::direct_in(&closure.proto, params, args, budget, |_| false)?;
        if flags & super::translate::FN_ARROW == 0 && !i.class_info.is_empty() {
            let Value::Obj(o) = callee else { return None };
            if i.class_info.contains_key(&(crate::value::Gc::as_ptr(o) as usize)) {
                return None;
            }
        }
        i.try_leaf_ticks(result.1).then_some(result)
    }

    #[inline(always)]
    unsafe fn frame_enter_quick(
        &mut self,
        c: &lumen_vm::bytecode::Closure<Self>,
        callee: &Value,
        regs: *mut Value,
        nargs: usize,
        caller: Option<(&lumen_vm::bytecode::Proto<Self>, usize)>,
    ) -> bool {
        super::native_call::enter_quick(&mut self.0, &c.proto.data, callee, regs, nargs, caller.map(|(p, pc)| (&p.data, pc - 1)))
    }

    #[inline(always)]
    unsafe fn frame_leave_quick(&mut self, regs: *mut Value, ret: *mut Value) -> bool {
        super::native_call::leave_quick(&mut self.0, regs, ret)
    }

    #[inline]
    fn frame_enter(&mut self, th: &mut JsThread, at: FrameEntry) -> Result<(), Value> {
        let r = super::enter_direct(&mut self.0, th, at);
        self.lift(r)
    }

    #[inline]
    fn frame_leave(&mut self, th: &mut JsThread, ret: Option<(usize, usize)>) {
        super::leave_direct(&mut self.0, th, ret);
    }

    const TAIL_NEST: u32 = super::TAIL_NEST;

    #[inline]
    fn tail_start(&self) -> u32 {
        super::tail_start(&self.0)
    }

    #[inline]
    fn tail_call_ok(&mut self, _: &JsThread) -> bool {
        super::tail_call_ok(&self.0)
    }

    fn tail_leaves(&self, callee: &Value) -> bool {
        super::tail_leaves(&self.0, callee)
    }

    fn tail_leave(&mut self, th: &mut JsThread, func: usize, nargs: usize) {
        super::tail_leave(&mut self.0, th, func, nargs);
    }

    fn frame_drop(&mut self) -> bool {
        super::drop_below(&mut self.0)
    }

    fn frame_tail(&mut self, th: &mut JsThread, at: FrameEntry) -> Result<(), Value> {
        let r = super::tail_direct(&mut self.0, th, at);
        self.lift(r)
    }

    #[cfg(feature = "jit")]
    const JIT_RESOLVE: Option<unsafe extern "C" fn(*const u8) -> *const u8> = Some(resolve_direct);
    #[cfg(feature = "jit")]
    const JIT_LEAF_GLOBAL: Option<unsafe extern "C" fn(*mut u8, *const u64, *const u8, u32) -> u64> = Some(leaf_global);
    #[cfg(feature = "jit")]
    const JIT_LEAF_FIELD: Option<unsafe extern "C" fn(*mut u8, *const u8, *const u8, u32, *const u8) -> u64> = Some(leaf_field);

    #[cfg(feature = "jit")]
    const JIT_LEAF_ELEM: Option<lumen_vm::bytecode::jit::ElemLeaf> = Some(lumen_vm::bytecode::jit::ElemLeaf {
        fill: leaf_fill,
        plain: leaf_plain,
        get: leaf_elem,
        at: leaf_elem_at,
        writes: super::emit::layout::WINDOWS,
    });

    const NIL_NUM: Option<f64> = Some(f64::NAN);
    #[cfg(feature = "jit")]
    const JIT_GLOBAL_GET: Option<lumen_vm::bytecode::jit::GlobalGetFn<Self>> = Some(super::emit::layout::global_get);

    #[cfg(feature = "jit")]
    const JIT_GLOBAL_SET: Option<lumen_vm::bytecode::jit::GlobalSetFn<Self>> = Some(super::emit::layout::global_set);

    #[cfg(feature = "jit")]
    const JIT_GLOBAL_CLASS: lumen_codegen::ir::AliasClass = super::emit::layout::VARIABLE_CLASS;

    #[cfg(feature = "jit")]
    fn jit_view(&mut self, given: std::sync::Arc<lumen_vm::bytecode::jit::Given<Self>>) -> Self::JitView {
        super::emit::layout::View::new(&self.0, given)
    }

    #[cfg(feature = "jit")]
    fn jit_look_at(&mut self, given: std::sync::Arc<lumen_vm::bytecode::jit::Given<Self>>) -> Self::JitLook {
        super::emit::layout::Look::new(&self.0, given)
    }

    #[cfg(feature = "jit")]
    fn jit_still(&self, look: &Self::JitLook, p: &lumen_vm::bytecode::Proto<Self>) -> bool {
        look.still(&self.0, p)
    }

    #[cfg(feature = "jit")]
    fn jit_saw(&mut self, view: &mut Self::JitView, p: &lumen_vm::bytecode::Proto<Self>, walk: &std::sync::Arc<lumen_vm::bytecode::jit::Walk<Self>>) {
        view.saw(p, walk);
    }

    fn first_line(p: &lumen_vm::bytecode::Proto<Self>) -> u32 {
        p.data.ir.as_ref().map_or(0, |ir| match &*ir.func.lazy.borrow() {
            Some(body) => body.line,
            None => ir.func.source.first_line(),
        })
    }

    #[cfg(feature = "jit")]
    fn jit_apart(&self) -> bool {
        self.0.cpu_prof.is_some()
    }

    #[cfg(feature = "jit")]
    fn jit_look(&mut self, look: &mut Self::JitLook, p: &lumen_vm::bytecode::Proto<Self>, pc: usize, insn: &Insn, object: Option<u64>) -> Option<lumen_vm::bytecode::jit::Known> {
        if insn.op().is_none() {
            look.look_made(&self.0, p, insn);
            if let ExtJit::Own { site, .. } = Self::jit_ext(insn) {
                look.look_values(site_ways(p.ic(site as usize)));
            }
            if let Some(class) = object.filter(|_| crate::ir::runtime::is_instance_of(insn)) {
                look.look_class(&self.0, class);
            }
            return None;
        }
        if matches!(insn.op(), Some(lumen_vm::bytecode::Op::GetField | lumen_vm::bytecode::Op::SetField)) {
            look.look_key(insn.k(), || field_key(&mut self.0, p, insn.k()));
        }
        match insn.op() {
            Some(lumen_vm::bytecode::Op::NewCell) => {
                look.look_cells();
                return None;
            }
            Some(lumen_vm::bytecode::Op::NewClosure) => {
                look.look_functions(&self.0, p, insn.du());
                return None;
            }
            Some(lumen_vm::bytecode::Op::GetField) => {}
            Some(lumen_vm::bytecode::Op::GetUpvalCell) => return look.look_cell(object?).map(lumen_vm::bytecode::jit::Known::Word),
            Some(lumen_vm::bytecode::Op::SetUpvalCell) => {
                look.write_cell(object?);
                return None;
            }
            Some(lumen_vm::bytecode::Op::SetField) => {
                look.look_shapes(&self.0, insn.k(), site_ways(p.ic(insn.ic())));
                look.look_values(site_ways(p.ic(insn.ic())));
                return None;
            }
            _ => return look.look_name(&self.0, p, pc, insn).map(lumen_vm::bytecode::jit::Known::Word),
        }
        let cells = p.ic(insn.ic());
        // SAFETY: they are those of a live site.
        let full = unsafe { crate::bytecode::PropCaches::full(&*cells) };
        look.look_kind(&self.0, p, (pc, insn.k()), site_ways(cells), full);
        look.look_values(site_ways(cells));
        look.look_field(object?, p, insn.k())
    }

    #[cfg(feature = "jit")]
    const JIT_SORT: Option<lumen_vm::bytecode::jit::SortSpec> =
        Some(lumen_vm::bytecode::jit::SortSpec { tag: super::emit::TAG_OBJ, of: super::emit::layout::shape_at, is_early: crate::value::is_early });

    #[cfg(feature = "jit")]
    fn jit_sorts(look: &Self::JitLook, pc: usize) -> &[(u32, lumen_vm::bytecode::jit::Known)] {
        look.sorts(pc)
    }

    #[cfg(feature = "jit")]
    fn jit_look_new(
        &mut self, look: &mut Self::JitLook, (_, pc): (&lumen_vm::bytecode::Proto<Self>, usize), insn: &Insn,
        held: &dyn Fn(usize) -> Option<u64>, by: Option<&lumen_vm::bytecode::jit::Pin>,
    ) -> Option<(u64, lumen_vm::bytecode::jit::RecordMake<Self>)> {
        if insn.opcode() == crate::ir::runtime::code::NEW_OBJECT && insn.c() == 0 {
            return look.look_empty(&self.0, insn);
        }
        if insn.opcode() != ext::NEW_PREP {
            return None;
        }
        look.look_new(&mut self.0, pc, insn, held(insn.a()), by)
    }

    #[cfg(feature = "jit")]
    fn jit_look_gives(
        &mut self, look: &mut Self::JitLook, p: &lumen_vm::bytecode::Proto<Self>, insn: &Insn, held: &dyn Fn(usize) -> Option<u64>,
    ) -> Option<lumen_vm::bytecode::jit::Known> {
        look.look_gives(&self.0, p, insn, held)
    }

    #[cfg(feature = "jit")]
    fn jit_fill_target(insn: &Insn) -> Option<usize> {
        (insn.opcode() == crate::ir::runtime::code::NEW_TARGET).then(|| insn.a())
    }

    #[cfg(feature = "jit")]
    fn jit_fills(&mut self, target: &Value) {
        self.0.constructs(target.clone());
    }

    #[cfg(feature = "jit")]
    fn jit_looked(&mut self, view: &mut Self::JitView) {
        view.looked();
    }

    #[cfg(feature = "jit")]
    const JIT_STEADY_FIELD: Option<lumen_vm::bytecode::jit::SteadyFieldFn<Self>> = Some(super::emit::layout::steady_field);
    #[cfg(feature = "jit")]
    const JIT_STEADY_CELL: Option<lumen_vm::bytecode::jit::SteadyCellFn<Self>> = Some(super::emit::layout::steady_cell);
    #[cfg(feature = "jit")]
    const JIT_KIND_FIELD: Option<lumen_vm::bytecode::jit::KindFieldFn<Self>> = Some(super::emit::layout::kind_field);

    #[cfg(feature = "jit")]
    const JIT_FRAME: Option<lumen_vm::bytecode::jit::FrameLeaves> = Some(lumen_vm::bytecode::jit::FrameLeaves {
        enter: super::native_call::enter_fast,
        leave: super::native_call::leave_fast,
        inline: Some((2, super::native_call::SITE_INLINE)),
        fills: Some(lumen_vm::bytecode::jit::FillLeaves { word: 2, mask: super::native_call::SITE_FILLS, result: Some(super::emit::TAG_OBJ) }),
    });

    #[cfg(feature = "jit")]
    const JIT_LATE: Option<lumen_vm::bytecode::jit::LateFrames<Self>> = Some(lumen_vm::bytecode::jit::LateFrames {
        plain: super::native_call::plain_callee,
        callee: super::native_call::late_callee,
        site: super::native_call::plain_call,
        count: super::emit::layout::count_call,
        idle: |lang| lang.0.count_idle_call(),
        enter: super::native_call::enter_late,
    });

    #[cfg(feature = "jit")]
    #[inline]
    fn jit_count_call(&mut self) -> bool {
        let i = &mut self.0;
        !i.vm_shared.construct_next && i.leaf_may_run() && i.try_leaf_ticks(1)
    }

    #[cfg(feature = "jit")]
    const JIT_FUNCTION: Option<lumen_vm::bytecode::jit::FunctionSpec> = Some(lumen_vm::bytecode::jit::FunctionSpec {
        closure: super::emit::layout::function_closure,
        scope: super::emit::layout::function_scope,
    });

    #[cfg(feature = "jit")]
    const JIT_MAKE: Option<lumen_vm::bytecode::jit::MakeSpec> = Some(lumen_vm::bytecode::jit::MakeSpec {
        cell: super::emit::layout::place_cell,
        function: super::emit::layout::place_function,
        writes: super::emit::layout::MAKE_WRITES,
    });

    const YIELD_ANYWHERE: bool = false;

    #[inline]
    #[cfg(feature = "jit")]
    fn jit_unseen(&mut self, running: Option<(&lumen_vm::bytecode::Proto<Self>, u64)>) {
        // SAFETY: `jit_scope` and `jit_bind` give the address of an environment that the function keeps.
        let env = |scope: u64| std::mem::ManuallyDrop::new(unsafe { crate::interpreter::Env::from_raw(scope as usize as *const _) });
        self.0.vm_shared.unseen = running.map(|(p, scope)| (std::ptr::from_ref(p.data.chunk()), env(scope)));
    }

    #[inline]
    #[cfg(feature = "jit")]
    fn jit_scope(&self) -> u64 {
        self.0.vm_shared.frames.last().map_or(0, |f| std::rc::Rc::as_ptr(&f.env) as u64)
    }

    #[cfg(feature = "jit")]
    const CALL_FEEDBACK: bool = true;

    const NATIVE_LEAVES: bool = true;

    #[inline]
    fn native_leaf(
        &mut self,
        at: (&lumen_vm::bytecode::Proto<Self>, usize),
        callee: &Value,
        receiver: Option<&Value>,
        args: &[Value],
    ) -> Option<Result<Value, Value>> {
        let i = &mut self.0;
        if i.vm_shared.construct_next || !i.leaf_may_run() {
            return None;
        }
        let f = i.leaf_native(callee)?;
        if i.is_leaf_op(f) {
            // Converting an object may run its `valueOf`.
            if args.iter().any(|v| matches!(v, Value::Obj(_))) {
                return None;
            }
            let site = at.0.data.call_site(at.1);
            if let Some(jpc) = site {
                i.cur_site = crate::interpreter::frames::SITE_PC | jpc as u32;
            }
            let result = i.call_native_fast(f, receiver?.clone(), args);
            return Some(result.map_err(|e| self.call_failed(site.map(|jpc| (jpc, at.0.data.chunk)), callee, e)));
        }
        i.try_native_leaf(f, receiver?, args).map(Ok)
    }

    const MATH: bool = true;

    const EACH: bool = true;

    #[inline]
    fn each_call(&self, f: &Value) -> Option<lumen_vm::bytecode::EachOp> {
        let Value::Obj(o) = f else { return None };
        let b = o.try_borrow().ok()?;
        let crate::value::Callable::Native(f) = &b.call else { return None };
        crate::builtins::each_fn(*f as usize)
    }

    #[cfg(all(feature = "jit", feature = "compiler"))]
    fn body_call(&self, f: &Value) -> Option<lumen_vm::bytecode::BodyCall> {
        self.0.leaf_native(f).and_then(|_| self.0.op_info_of(f)).and_then(|op| op.body)
    }

    #[cfg(feature = "jit")]
    fn word_call(&self, callee: &Value) -> Option<lumen_vm::bytecode::jit::WordFn> {
        let Value::Obj(o) = callee else { return None };
        let b = o.try_borrow().ok()?;
        let crate::value::Callable::Native(f) = &b.call else { return None };
        crate::builtins::collections::word_fn(*f)
            .or_else(|| crate::builtins::string_words::word_fn(*f))
            .or_else(|| crate::builtins::quick::word_fn(*f))
            .or_else(|| self.0.leaf_native(callee).and_then(|_| self.0.op_words_of(callee)))
    }

    #[cfg(feature = "jit")]
    const RAW_ENTRIES: bool = true;

    #[cfg(feature = "jit")]
    fn raw_entry(&self, f: &Value) -> Option<lumen_bind::RawEntry> {
        self.0.leaf_native(f).and_then(|_| self.0.raw_op_of(f))
    }

    #[cfg(feature = "jit")]
    fn raw_error(&mut self, th: &mut JsThread, call: NativeCall, error: lumen_bind::NativeError) -> Value {
        let callee = th.slot(call.func);
        let site = self.call_site(th);
        let e = self.0.as_native(callee, th.slot(call.func - 1), |it| <crate::embed::JsHost as lumen_bind::Host>::error(it, error));
        self.call_failed(site, callee, Abrupt::Throw(e))
    }

    #[cfg(feature = "jit")]
    fn raw_wide(&mut self, th: &mut JsThread, call: NativeCall, n: i128) -> Result<Value, Value> {
        let callee = th.slot(call.func);
        let site = self.call_site(th);
        self.0
            .as_native(callee, th.slot(call.func - 1), |it| <crate::embed::JsHost as lumen_bind::Host>::from_int(it, n))
            .map_err(|e| self.call_failed(site, callee, Abrupt::Throw(e)))
    }

    #[cfg(feature = "jit")]
    #[inline]
    fn native_called(&self, f: &Value, _: &[Value]) -> Option<usize> {
        self.passes_call(f).is_none().then_some(0)
    }

    #[cfg(feature = "jit")]
    const JIT_EACH: Option<for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, lumen_codegen::Value, lumen_codegen::Block) -> lumen_codegen::Value> =
        Some(super::emit::layout::length);
    #[cfg(feature = "jit")]
    const JIT_JOIN: Option<lumen_vm::bytecode::jit::JoinSpec> = Some(lumen_vm::bytecode::jit::JoinSpec {
        tag: super::emit::TAG_STR,
        of: || std::sync::Arc::new(super::emit::records::Joined),
        others: 1 | 1 << 2 | 1 << 3 | 1 << 4,
        // SAFETY: the shared JIT passes a prototype of this language.
        adds: |p, after| unsafe { &*p.cast::<lumen_vm::bytecode::Proto<JsLang>>() }.data.mark(after).is_none(),
        short: super::emit::layout::guard_short,
        length: written_length,
        text: crate::ir::runtime::formats,
    });

    #[cfg(feature = "jit")]
    const JIT_EACH_LIST: Option<lumen_vm::bytecode::jit::EachList> = Some(super::super::walk::LIST);

    #[inline]
    fn math_call(&self, f: &Value, _: &[Value]) -> Option<MathCall> {
        let Value::Obj(o) = f else { return None };
        let b = o.try_borrow().ok()?;
        let crate::value::Callable::Native(f) = &b.call else { return None };
        crate::builtins::math::math_fn(*f as usize).map(|f| MathCall { f: *f, at: 0 })
    }

    fn ext_target_aux(insn: &Insn) -> Option<usize> {
        match insn.opcode() {
            ext::NEW_PREP => Some(2),
            op if crate::ir::runtime::jumps(op) => Some(1),
            _ => None,
        }
    }

    fn fold_uses(insn: &Insn) -> Option<FoldUses> {
        const NONE: (u8, u8) = (0, 0);
        let (a, b, c) = (insn.a() as u8, insn.b() as u8, insn.c() as u8);
        let (reads, writes) = match insn.opcode() {
            ext::LOOSE_EQ | ext::LOOSE_NE => ([(b, 1), (c, 1)], (a, 1)),
            op if (ext::BIT..ext::BIT_END).contains(&op) => ([(b, 1), (c, 1)], (a, 1)),
            ext::NEW_PREP => ([(a, b.saturating_add(1)), NONE], (a, b.saturating_add(2))),
            _ => return None,
        };
        Some(FoldUses { reads, writes })
    }

    fn fold_ext<'a>(insn: &Insn, reg: &dyn Fn(usize) -> Option<&'a Value>) -> Option<Value> {
        let pair = || Some((reg(insn.b())?, reg(insn.c())?));
        match insn.opcode() {
            ext::LOOSE_EQ | ext::LOOSE_NE => {
                // Only operands that need no conversion.
                let eq = match pair()? {
                    (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
                    (x @ Value::Num(_), y @ Value::Num(_))
                    | (x @ Value::Bool(_), y @ Value::Bool(_))
                    | (x @ Value::Str(_), y @ Value::Str(_)) => strict_equals(x, y),
                    _ => return None,
                };
                Some(Value::Bool(eq != (insn.opcode() == ext::LOOSE_NE)))
            }
            op if (ext::BIT..ext::BIT_END).contains(&op) => match pair()? {
                (Value::Num(x), Value::Num(y)) => Some(Value::Num(BIT_KINDS[(op - ext::BIT) as usize].num(*x, *y))),
                _ => None,
            },
            _ => None,
        }
    }

    fn fold_moved(data: &mut Data, moved: &Moved) {
        data.moved(moved);
    }

    fn ext_suspends(insn: &Insn) -> bool {
        insn.opcode() == crate::ir::runtime::code::AWAIT
    }

    #[cfg(feature = "jit")]
    fn jit_entry_reg(p: &lumen_vm::bytecode::Proto<Self>, r: usize, nargs: usize) -> lumen_vm::bytecode::jit::EntryReg {
        use super::translate::{FN_ARROW, FN_KNOWN, FN_STRICT, FN_SUSPENDS};
        use lumen_vm::bytecode::jit::EntryReg;
        let flags = p.data.fn_flags.get();
        let chunk = p.data.chunk();
        if flags & (FN_KNOWN | FN_SUSPENDS) != FN_KNOWN {
            return EntryReg::Unknown;
        }
        if r < chunk.n_params {
            return if r < nargs { EntryReg::Arg(r) } else { EntryReg::Nil };
        }
        if r < chunk.n_slots {
            return match chunk.list_in(r) {
                Some(rest) => EntryReg::List { from: if rest { chunk.n_params } else { 0 }, function: !rest && names_function(p) },
                None => EntryReg::Nil,
            };
        }
        if r > chunk.n_slots || flags & FN_ARROW != 0 {
            return EntryReg::Unknown;
        }
        // A sloppy function's `this` is its receiver only when that is an object.
        if flags & FN_STRICT != 0 {
            EntryReg::Receiver
        } else {
            EntryReg::ReceiverTagged(super::emit::TAG_OBJ)
        }
    }

    #[cfg(feature = "jit")]
    fn jit_entry_list(p: &lumen_vm::bytecode::Proto<Self>, r: usize, count: usize) -> Option<std::sync::Arc<dyn lumen_vm::bytecode::jit::RecordKind>> {
        use super::emit::records::{Arguments, List};
        Some(if p.data.chunk().list_in(r)? { std::sync::Arc::new(List::of(count)) } else { std::sync::Arc::new(Arguments { count, callee: names_function(p) }) })
    }

    #[cfg(feature = "jit")]
    fn jit_bind(&mut self, callee: &Value, caller: &lumen_vm::bytecode::Proto<Self>, pc: usize) -> [u64; 4] {
        super::native_call::bind_site(&self.0, callee, caller, pc)
    }

    #[inline]
    #[cfg(feature = "jit")]
    fn jit_rebind(&mut self, callee: &Value, words: &mut [u64; 4], _: &lumen_vm::bytecode::Proto<Self>, _: usize) {
        super::native_call::rebind_site(callee, words);
    }

    #[cfg(feature = "jit")]
    fn jit_call_epoch(&self) -> *const u32 {
        super::call_epoch()
    }

    #[cfg(feature = "jit")]
    const JIT_HELD: Option<lumen_vm::bytecode::jit::HeldFn> = Some(super::emit::layout::held_by);

    #[cfg(feature = "jit")]
    const JIT_SEQUENCE: Option<lumen_vm::bytecode::jit::SequenceSpec<Self>> = Some(lumen_vm::bytecode::jit::SequenceSpec {
        len: super::emit::layout::length,
        at: super::emit::layout::array_element,
        len_native: super::emit::layout::length_here,
        start: crate::ir::runtime::loop_start,
        steps: super::emit::layout::plain_sequence,
        close: crate::ir::runtime::loop_close,
        closes: super::emit::layout::plain_close,
        next: Some(crate::ir::runtime::next_leaf),
        usual: super::emit::layout::usual_steps,
        text: Some(lumen_vm::bytecode::jit::TextSteps { tag: super::emit::TAG_STR, at: super::emit::layout::step_character }),
        unpack: crate::ir::runtime::unpacks,
        extend: crate::ir::runtime::extends,
        copy: Some(crate::builtins::quick::spread_list),
        append: crate::ir::runtime::appends,
        list: |count, grows| std::sync::Arc::new(super::emit::records::List { count, grows }),
        given: crate::builtins::collections::given_elements,
        entry: Some(crate::builtins::collections::word_entry),
        step: Some(super::emit::layout::step_entry),
        start_entries: Some(crate::ir::runtime::word_start),
        usual_entries: super::emit::layout::usual_cursors,
        pairs: |at| crate::builtins::collections::LoopAt::of(at).is_some_and(|at| at.kind == 2),
        pair: || std::sync::Arc::new(super::emit::records::List::of(2)),
    });

    #[cfg(feature = "jit")]
    const JIT_COPY: Option<lumen_vm::bytecode::jit::CopySpec> = Some(lumen_vm::bytecode::jit::CopySpec {
        of: crate::ir::runtime::copies,
        empty: super::emit::layout::ordinary,
        seen: super::emit::layout::copied_from,
        words: super::emit::layout::copied_words,
    });

    #[cfg(feature = "jit")]
    const JIT_ELEM: Option<ElemSpec> = Some(ElemSpec {
        get: elem_get,
        set_num: Some(elem_set_num),
        get_native: Some(elem_get_native),
        set_num_native: Some(elem_set_num_native),
        get_view: Some(elem_get_view),
        set_num_view: Some(elem_set_num_view),
        view_ref: Some(lumen_vm::bytecode::jit::ElemViewRef {
            at: super::emit::layout::elem_view_at,
            put: super::emit::layout::elem_view_put,
        }),
        plain: Some(lumen_vm::bytecode::jit::ElemPlainRef {
            at: super::emit::layout::elem_any_at,
            class: super::emit::layout::ELEMENT_CLASS,
        }),
        append: Some(crate::builtins::collections::APPEND),
        get_key: Some(crate::builtins::collections::GET_KEY),
        set_key: Some(crate::builtins::collections::SET_KEY),
        put: Some(crate::builtins::collections::PUT),
        text: Some(crate::builtins::string_words::CHARACTER),
        words: PackFns::direct::<crate::value::JsPack>(),
        tags: 1 << super::emit::TAG_OBJ,
    });

    #[cfg(feature = "jit")]
    fn jit_elem_grows(&self, v: &Value, key: &Value) -> bool {
        let (Value::Obj(o), Value::Num(n)) = (v, key) else { return false };
        o.try_borrow().is_ok_and(|b| {
            let is = |len: f64| len == *n;
            matches!(b.exotic, crate::value::Exotic::Array)
                && (b.props.packed_elements().is_some_and(|all| is(all.len() as f64) || crate::eval::array_index(*n).and_then(|at| all.get(at as usize)).is_some_and(|e| e.is_hole()))
                    || matches!(b.props.length_property().map(|p| p.value()), Some(Value::Num(len)) if is(len)))
        })
    }

    #[cfg(feature = "jit")]
    #[inline]
    fn jit_is_view(&self, v: &Value) -> bool {
        let Value::Obj(o) = v else { return false };
        o.try_borrow().is_ok_and(|b| !b.ic_plain.get() && matches!(b.exotic, crate::value::Exotic::None))
    }

    #[cfg(feature = "jit")]
    fn jit_elem_class(&self, v: &Value) -> lumen_vm::bytecode::jit::ElemClass {
        use lumen_vm::bytecode::jit::ElemClass;
        let o = match v {
            Value::Obj(o) => o,
            Value::Str(_) => return ElemClass::Text,
            _ => return ElemClass::Other,
        };
        if o.borrow().ic_plain.get() {
            return ElemClass::Ordinary;
        }
        if let Some(code) = crate::builtins::typedarray::win_kind(o) {
            return ElemClass::View(code);
        }
        match self.0.typed_arrays.get(&(crate::value::Gc::as_ptr(o) as usize)) {
            Some(info) => crate::builtins::typedarray::win_code(info.kind).map_or(ElemClass::Other, ElemClass::View),
            None => ElemClass::Ordinary,
        }
    }

    #[cfg(feature = "jit")]
    const JIT_FIELD: Option<IcFieldSpec<crate::bytecode::IcState>> = Some(IcFieldSpec {
        get: field_get,
        words: PackFns::direct::<crate::value::JsPack>(),
        tags: 1 << super::emit::TAG_OBJ,
        values: Some(super::emit::layout::field_values),
        getter: Some(|fb, cells, obj, miss| super::emit::layout::accessor_word(fb, obj, site_ways(cells), std::mem::offset_of!(crate::value::Accessors, get), miss)),
        full: |cells| unsafe { crate::bytecode::PropCaches::full(&*cells) },
        kinds: |cells| site_ways(cells).filter(|c| c.get().depth != crate::bytecode::IC_EMPTY).count(),
        calls: |cells| {
            let getter = |d: u8| d < 0x80 && d & crate::bytecode::IC_GETTER != 0;
            site_ways(cells).any(|c| getter(c.get().depth))
        },
        key: Some(|view, p, k| unsafe { (*view.cast::<super::emit::layout::View>()).key(p, k) }),
        num: Some(lumen_vm::bytecode::jit::FieldNum {
            key: length_key,
            tags: 1 << super::emit::TAG_OBJ | 1 << super::emit::TAG_STR,
            get: super::emit::layout::length,
            get_here: super::emit::layout::length_here,
            get_native: Some(super::emit::layout::length_native),
            get_view: Some(super::emit::layout::length_view),
        }),
        set: Some(lumen_vm::bytecode::jit::FieldSet {
            plain_ref: field_plain_ref,
            plain_put: super::emit::layout::prop_put_plain,
            adds: |view, cells| !super::emit::layout::create_ways(view, cells, site_ways(cells)).is_empty(),
            create: field_create,
            put: field_put,
            writes: super::emit::layout::PROPERTY_WRITES,
            setter: Some(|fb, cells, obj, miss| super::emit::layout::accessor_word(fb, obj, site_ways(cells), std::mem::offset_of!(crate::value::Accessors, set), miss)),
        }),
    });

    #[cfg(feature = "jit")]
    const AOT_SLOT_FIELD: Option<lumen_vm::bytecode::jit::LiveSlotFn> = Some(super::emit::layout::live_field);

    #[cfg(feature = "jit")]
    const JIT_SLOT_FIELD: Option<lumen_vm::bytecode::jit::SlotSpec<crate::bytecode::IcState>> = Some(lumen_vm::bytecode::jit::SlotSpec {
        layout: lumen_vm::bytecode::jit::SlotLayout::Word(PackFns::direct::<crate::value::JsPack>()),
        class: super::emit::layout::VALUE_CLASS,
        get: None,
        set: Some(field_slot),
    });

    fn call_native(&mut self, _: &mut JsThread, _: NativeCall) -> Result<NativeRet, Value> {
        Err(self.vm_error(VmError::BadOp(lumen_vm::bytecode::Op::Call as u8)))
    }

    fn ext_len(op: u8, _: u32) -> usize {
        if op == ext::NEW_PREP {
            3
        } else {
            2
        }
    }

    fn ext(&mut self, th: &mut JsThread, cx: ExtCtx<'_, Self>) -> Result<ExtFlow<Value>, Value> {
        super::ext::run(self, th, cx)
    }

    const EXT_LEAF: bool = true;

    #[inline(always)]
    unsafe fn ext_leaf(&mut self, cl: &lumen_vm::bytecode::Closure<Self>, pc: usize, insn: &Insn, regs: *mut Value) -> bool {
        let p: &lumen_vm::bytecode::Proto<Self> = &cl.proto;
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        let op = insn.opcode();
        match op {
            ext::LOOSE_EQ | ext::LOOSE_NE => {
                let eq = match (&*regs.add(b), &*regs.add(c)) {
                    (Value::Num(x), Value::Num(y)) => x == y,
                    (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
                    (Value::Undefined | Value::Null, Value::Num(_) | Value::Bool(_))
                    | (Value::Num(_) | Value::Bool(_), Value::Undefined | Value::Null) => false,
                    (Value::Bool(x), Value::Bool(y)) => x == y,
                    _ => return false,
                };
                put_reg(regs.add(a), Value::Bool(eq != (op == ext::LOOSE_NE)));
                true
            }
            op if (ext::BIT..ext::BIT_END).contains(&op) => {
                let (Value::Num(x), Value::Num(y)) = (&*regs.add(b), &*regs.add(c)) else {
                    return false;
                };
                let v = Value::Num(BIT_KINDS[(op - ext::BIT) as usize].num(*x, *y));
                put_reg(regs.add(a), v);
                true
            }
            #[cfg(feature = "jit")]
            op if (ext::IR..ext::IR_END).contains(&op) => match crate::ir::runtime::jit(insn) {
                ExtJit::Leaf { leaf, .. } => {
                    let (lang, p) = (std::ptr::from_mut(self), std::ptr::from_ref(p));
                    leaf(lang.cast(), p.cast(), pc as u32, regs.cast()) == 0
                }
                ExtJit::Own { leaf, .. } => {
                    let (lang, p) = (std::ptr::from_mut(self), std::ptr::from_ref(p));
                    leaf(lang.cast(), p.cast(), pc as u32, regs.cast()) == 0
                }
                ExtJit::Move { dst, src, deny, .. } => {
                    let from = &*regs.add(src as usize);
                    if deny >> tag(from) & 1 != 0 {
                        return false;
                    }
                    if dst != src {
                        let v = from.clone();
                        put_reg(regs.add(dst as usize), v);
                    }
                    true
                }
                _ => false,
            },
            _ => {
                let _ = (p, pc);
                false
            }
        }
    }

    fn vm_error(&mut self, e: VmError<'_, Value>) -> Value {
        let a = match e {
            VmError::StackOverflow => {
                self.0.vm_shared.construct_next = false;
                self.0.throw("RangeError", "Maximum call stack size exceeded")
            }
            VmError::NotCallable(_) => self.0.throw("TypeError", "not a function"),
            VmError::ForLoop(..) | VmError::YieldOutside => self.0.throw("TypeError", "invalid operation"),
            VmError::BadOp(op) => self.0.throw("InternalError", format!("shared loop: bad op {op}")),
            VmError::OutOfTicks(message) => self.0.throw("Error", message),
        };
        self.abrupt(a)
    }

    #[inline]
    unsafe fn let_die(w: u64) -> bool {
        let w = std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(w));
        let Some(at) = crate::value::JsPacked::obj_ptr(&*w) else { return false };
        // SAFETY: the caller's.
        unsafe { lumen_vm::heap::die(std::ptr::NonNull::new_unchecked(at.cast_mut())) };
        true
    }

    fn passes_handler(exc: &Value, p: &lumen_vm::bytecode::Proto<JsLang>, pc: usize) -> bool {
        p.data.ir.as_ref().is_some_and(|ir| crate::ir::suspend::is_closing(exc) && !ir.cleanup.contains(&(pc as u32)))
    }

    #[inline]
    fn catchable(&self, exc: &Value) -> bool {
        // A `catch` around the body of a loop must not keep a stopped realm running.
        !matches!(exc, Value::Empty) && !self.0.terminating
    }

    #[inline(always)]
    fn debug_slot(&mut self) -> Option<&mut lumen_vm::bytecode::debug::DebugSlot<Self>> {
        Some(&mut self.0.vm_shared.debug)
    }

    fn debug_repr(&mut self, v: &Value) -> String {
        self.0.console_format(std::slice::from_ref(v)).unwrap_or_else(|| "?".into())
    }

    const SAFEPOINTS: bool = true;

    #[inline]
    fn tick_budget(&self) -> Option<&lumen_common::limits::TickBudget> {
        self.0.ticks.as_ref()
    }

    fn safepoint(&mut self, _: &mut JsThread) -> Result<(), Value> {
        let r = self.0.gc_check();
        self.lift(r)
    }
}

/// Whether the running function awaits the result of `call` next and nothing else reads it.
fn awaits_result(th: &JsThread, call: &NativeCall) -> bool {
    use crate::ir::runtime::code;
    let Some(f) = th.frames().next() else { return false };
    let (mut at, mut pc) = (call.func - f.base, f.pc);
    while let Some(next) = f.proto.insn(pc) {
        if next.op() != Some(lumen_vm::bytecode::Op::Move) || next.b() != at {
            return next.opcode() == code::AWAIT && next.b() == at && next.c() == 1;
        }
        at = next.a();
        pc += usize::from(next.len);
    }
    false
}

fn initialize_binding(env: &crate::interpreter::Env, name: &str, v: Value) -> Result<(), Value> {
    let mut cur = Some(env.clone());
    while let Some(scope) = cur {
        let mut b = scope.borrow_mut();
        if b.with_obj().is_some() {
            return Err(v);
        }
        if let Some(bd) = b.vars.get_mut(name) {
            if bd.initialized || bd.import {
                return Err(v);
            }
            bd.value = v;
            bd.initialized = true;
            return Ok(());
        }
        let parent = b.parent.clone();
        drop(b);
        cur = parent;
    }
    Err(v)
}

/// Overwrite register `dst`, skipping the drop of a trivial old value.
///
/// # Safety
/// `dst` points to an initialized register.
#[inline(always)]
unsafe fn put_reg(dst: *mut Value, v: Value) {
    if <JsLang as Lang>::trivial(&*dst) {
        std::ptr::write(dst, v);
    } else {
        *dst = v;
    }
}

/// `Lang::JIT_ELEM`: dense elements of plain arrays and ordinary objects (the engine's layout
/// emitters).
#[cfg(feature = "jit")]
fn elem_get(fb: &mut lumen_codegen::FunctionBuilder<'_>, obj: lumen_codegen::Value, idx: lumen_codegen::Value, miss: lumen_codegen::Block) -> lumen_codegen::Value {
    super::emit::layout::elem_get_word(fb, obj, idx, miss)
}

/// `Lang::JIT_FIELD`: the engine's property-IC emitter over the site's cache state.
#[cfg(feature = "jit")]
fn field_get(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    obj: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> Option<lumen_codegen::Value> {
    let ic = super::emit::layout::prop_ic_cells(site_ways(cells))?;
    Some(super::emit::layout::prop_word(fb, obj, &ic, miss))
}

/// What `IcFieldSpec::key` gives: the string of the name, one for each name.
#[cfg(feature = "jit")]
fn field_key(i: &mut Interp, p: &lumen_vm::bytecode::Proto<JsLang>, k: usize) -> Option<(u64, lumen_vm::bytecode::jit::Pin)> {
    let Value::Num(n) = p.consts.get(k)? else { return None };
    let name = p.data.chunk().names.get(*n as usize)?;
    if name.as_bytes().first().is_none_or(|b| b.is_ascii_digit() || *b == 0) {
        return None;
    }
    let text = i.text_of(name);
    let word = crate::value::PackedValue::bits_of(&Value::Str(text.clone()));
    #[allow(clippy::arc_with_non_send_sync)]
    Some((word, std::sync::Arc::new(text)))
}

/// The ways of a site by its first one (`FieldSet`'s `cells`).
#[cfg(feature = "jit")]
pub(crate) fn site_ways<'a>(cells: *const Cell<crate::bytecode::IcState>) -> impl Iterator<Item = &'a Cell<crate::bytecode::IcState>> {
    // SAFETY: the shared JIT passes a site's first way.
    unsafe { crate::bytecode::PropCaches::ways(&*cells) }
}

/// `FieldSet::plain_ref`: the own writable property the site's ways resolve, its value droppable.
#[cfg(feature = "jit")]
fn field_plain_ref(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    obj: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> Option<lumen_codegen::Value> {
    let ic = super::emit::layout::prop_ic_cells(site_ways(cells)).filter(|ic| ic.has_own())?;
    Some(super::emit::layout::prop_plain_ref(fb, obj, &ic, miss))
}

/// `JIT_SLOT_FIELD`'s store: the value word of the own writable property the site's ways resolve.
#[cfg(feature = "jit")]
fn field_slot(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    cells: *const Cell<crate::bytecode::IcState>,
    _name: *const u8,
    obj: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> Option<lumen_codegen::Value> {
    let ic = super::emit::layout::prop_ic_cells(site_ways(cells)).filter(|ic| ic.has_own())?;
    Some(super::emit::layout::prop_word_ref(fb, obj, &ic, miss))
}
/// `FieldSet::put`.
#[cfg(feature = "jit")]
unsafe extern "C" fn field_put(lang: *mut u8, obj: u64, word: u64, name: u64, cells: *const u8) -> u64 {
    use crate::builtins::collections::borrowed;
    let (obj, v, name) = (borrowed(obj), borrowed(word), borrowed(name));
    let done = match (&*obj, &*name) {
        (Value::Obj(o), Value::Str(name)) => (*(lang as *mut JsLang)).0.replace_field(o, name, &v, &*cells.cast()),
        _ => None,
    };
    crate::builtins::string_words::own_word(done)
}

/// `FieldSet::create`: the engine's property creation over the site's creation ways.
#[cfg(feature = "jit")]
fn field_create(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    view: *const u8,
    cells: *const Cell<crate::bytecode::IcState>,
    obj: lumen_codegen::Value,
    word: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) -> bool {
    let ways = super::emit::layout::create_ways(view, cells, site_ways(cells));
    if ways.is_empty() {
        return false;
    }
    super::emit::layout::prop_create(fb, obj, &ways, word, miss);
    true
}

#[cfg(feature = "jit")]
fn elem_set_num(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    obj: lumen_codegen::Value,
    idx: lumen_codegen::Value,
    n: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) {
    super::emit::layout::elem_set_num(fb, obj, idx, n, miss)
}

/// `ElemSpec::get_native`: the same, and typed arrays through the element window.
#[cfg(feature = "jit")]
fn elem_get_native(fb: &mut lumen_codegen::FunctionBuilder<'_>, obj: lumen_codegen::Value, idx: lumen_codegen::Value, miss: lumen_codegen::Block) -> lumen_codegen::Value {
    super::emit::layout::elem_get_word_native(fb, obj, idx, miss)
}

/// `ElemSpec::get_view`: typed arrays through the element window only.
#[cfg(feature = "jit")]
fn elem_get_view(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    obj: lumen_codegen::Value,
    idx: lumen_codegen::Value,
    kinds: lumen_vm::bytecode::jit::ViewKinds,
    miss: lumen_codegen::Block,
) -> lumen_codegen::Value {
    super::emit::layout::elem_get_word_view(fb, obj, idx, kinds, miss)
}

/// `ElemSpec::set_num_view`: typed arrays through the element window only.
#[cfg(feature = "jit")]
fn elem_set_num_view(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    obj: lumen_codegen::Value,
    idx: lumen_codegen::Value,
    n: lumen_codegen::Value,
    kinds: lumen_vm::bytecode::jit::ViewKinds,
    miss: lumen_codegen::Block,
) {
    super::emit::layout::elem_set_num_view(fb, obj, idx, n, kinds, miss)
}

/// `ElemSpec::set_num_native`: the same, and typed arrays through the element window.
#[cfg(feature = "jit")]
fn elem_set_num_native(
    fb: &mut lumen_codegen::FunctionBuilder<'_>,
    obj: lumen_codegen::Value,
    idx: lumen_codegen::Value,
    n: lumen_codegen::Value,
    miss: lumen_codegen::Block,
) {
    super::emit::layout::elem_set_num_native(fb, obj, idx, n, miss)
}

/// `Lang::JIT_RESOLVE`: the closure native code calls directly for the value at `v`.
#[cfg(feature = "jit")]
unsafe extern "C" fn resolve_direct(v: *const u8) -> *const u8 {
    match &*(v as *const Value) {
        Value::Obj(o) => super::direct_closure(o).map_or(std::ptr::null(), |c| c as *const _ as *const u8),
        _ => std::ptr::null(),
    }
}

/// `Lang::JIT_LEAF_GLOBAL`: the name the `GetGlobal` at `pc` reads, from its cache, in the
/// environment `native_call::bind_site` bound (the one the frame of a direct call gets).
#[cfg(feature = "jit")]
unsafe extern "C" fn leaf_global(lang: *mut u8, words: *const u64, proto: *const u8, pc: u32) -> u64 {
    use lumen_vm::value::PackSpec;
    let hole = <crate::value::JsPack as PackSpec>::HOLE;
    let i = &(*(lang as *mut JsLang)).0;
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let Some(insn) = p.insn(pc as usize) else { return hole };
    let Some(Value::Num(op)) = p.consts.get(insn.k()) else { return hole };
    let envp = *words as *const std::cell::RefCell<crate::interpreter::Scope>;
    if envp.is_null() {
        return hole;
    }
    let chunk = p.data.chunk();
    let (_, c) = chunk.name_op(*op as usize);
    // SAFETY: the bound function holds its environment; this borrow takes no count.
    let env = std::mem::ManuallyDrop::new(crate::interpreter::Env::from_raw(envp));
    match chunk.name_ic_hit(i, &env, c) {
        // The binding keeps the value, so its word stays valid once this clone is released.
        Some(v) => crate::value::PackedValue::pack(v).bits(),
        None => hole,
    }
}

/// How long the text of the value of `word` is, which is a number, a truth value or nothing.
///
/// # Safety
/// `lang` is the interpreter.
#[cfg(feature = "jit")]
unsafe extern "C" fn written_length(lang: *mut u8, word: u64) -> f64 {
    let v = std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(word)).unpack();
    let n = match v {
        Value::Num(n) => match lumen_common::float::IntegerBuffer::default().exact(n) {
            Some(text) => text.len(),
            // SAFETY: the caller's.
            None => unsafe { &mut (*lang.cast::<JsLang>()).0 }.with_number(n, str::len),
        },
        Value::Bool(b) => if b { "true".len() } else { "false".len() },
        Value::Null => "null".len(),
        _ => "undefined".len(),
    };
    n as f64
}

/// `Lang::JIT_LEAF_FIELD`: the data property the `GetField` at `pc` of `p` names, found on the
/// ordinary object or array at `obj` or its prototypes (nothing found: `undefined`).
#[cfg(feature = "jit")]
unsafe extern "C" fn leaf_field(lang: *mut u8, obj: *const u8, proto: *const u8, pc: u32, cells: *const u8) -> u64 {
    use lumen_vm::value::PackSpec;
    let hole = <crate::value::JsPack as PackSpec>::HOLE;
    let kept = |v: Value| crate::value::PackedValue::pack(v).bits();
    let i = &(*(lang as *const JsLang)).0;
    let cache = &*cells.cast();
    let Value::Obj(o) = &*(obj as *const Value) else {
        let Some(insn) = (*(proto as *const lumen_vm::bytecode::Proto<JsLang>)).insn(pc as usize) else { return hole };
        let Some(name) = field_text(&*(proto as *const lumen_vm::bytecode::Proto<JsLang>), insn.k()) else { return hole };
        return (*(lang as *mut JsLang)).primitive_field(&*(obj as *const Value), name, cache).map_or(hole, kept);
    };
    // The object or its prototype keeps the value, so its word stays valid once the copy is released.
    if let Some(word) = Interp::ic_own_word(o, cache) {
        return word;
    }
    let p = &*(proto as *const lumen_vm::bytecode::Proto<JsLang>);
    let Some(insn) = p.insn(pc as usize) else { return hole };
    let Some(name) = field_text(p, insn.k()) else { return hole };
    // Index keys live among the elements.
    if name.as_bytes().first().is_none_or(|b| b.is_ascii_digit()) {
        return hole;
    }
    if let Some(v) = i.view_field(o, name) {
        return kept(v);
    }
    if let Some(v) = i.try_ic_get(o, name, cache) {
        return kept(v);
    }
    leaf_data(o, |props| props.get(name))
}

/// The texts `parts` one after another, which are not too long for one.
fn join_all(parts: &[crate::lstr::LStr]) -> crate::lstr::LStr {
    let refs: Vec<&crate::lstr::LStr> = parts.iter().collect();
    crate::lstr::LStr::concat_all(&refs)
        .unwrap_or_else(|| parts[1..].iter().fold(parts[0].clone(), |joined, p| crate::lstr::LStr::join(&joined, p)))
}

#[cfg(feature = "jit")]
impl JsLang {
    /// The text of `values`, texts and others with a fixed text, one after another.
    pub(crate) fn joined(&mut self, values: &[Value]) -> crate::lstr::LStr {
        match values {
            [Value::Str(s)] => s.clone(),
            [Value::Num(n)] => self.0.number_text(*n),
            _ => self.join_short(values.iter()).unwrap_or_else(|| {
                let parts = values.iter().map(|v| match v {
                    Value::Str(s) => s.clone(),
                    Value::Num(n) => self.0.number_text(*n),
                    v => self.0.to_string(v).unwrap_or_else(|_| "".into()),
                });
                join_all(&parts.collect::<Vec<_>>())
            }),
        }
    }
}

/// `o.length = to` of an array that is at least that long.
fn shorten(o: &crate::value::Gc, to: &Value) -> bool {
    let Value::Num(n) = to else { return false };
    let len = *n as u32;
    let Ok(mut b) = o.try_borrow_mut() else { return false };
    f64::from(len) == *n && matches!(b.exotic, crate::value::Exotic::Array) && b.ic_plain.get() && b.props.shorten(len as usize)
}

/// The value of a word that something else keeps, none for the hole.
fn kept_value(bits: u64) -> Option<Value> {
    // SAFETY: the word is not released.
    let w = std::mem::ManuallyDrop::new(unsafe { crate::value::PackedValue::from_bits(bits) });
    (!w.is_hole()).then(|| w.unpack())
}

/// The data property `find` gives of the ordinary object or array `o` or its prototypes, as a
/// borrowed word: `undefined` when none has it, the hole when the read needs code.
pub(crate) fn leaf_data(o: &crate::value::Gc, find: impl Fn(&crate::value::Props) -> Option<crate::value::PropRef<'_>>) -> u64 {
    use crate::value::{Gc, Kinds, PackedValue};
    use lumen_vm::value::PackSpec;
    let hole = <crate::value::JsPack as PackSpec>::HOLE;
    let mut cur = Gc::as_ptr(o);
    for _ in 0..16 {
        // SAFETY: `cur` is `o` or a prototype of an object borrowed below, which holds it.
        let Ok(b) = (unsafe { &*cur }).try_borrow() else { return hole };
        if !b.is_plain(Kinds::PLAIN) {
            return hole;
        }
        match find(&b.props) {
            Some(prop) if prop.accessor() => return hole,
            // The object keeps the value, so its word stays valid once this clone is released.
            Some(prop) => return PackedValue::pack(prop.value()).bits(),
            None => {}
        }
        match b.proto.as_ref() {
            Some(next) => cur = Gc::as_ptr(next),
            None => return PackedValue::pack(Value::Undefined).bits(),
        }
    }
    hole
}

/// `ElemLeaf::at` of [`Lang::JIT_LEAF_ELEM`], for typed arrays.
#[cfg(feature = "jit")]
unsafe extern "C" fn leaf_elem_at(lang: *mut u8, obj: *const u8, n: f64, code: u32) -> *mut u8 {
    use crate::builtins::typedarray::{win_at, win_fill};
    let Value::Obj(o) = &*(obj as *const Value) else { return std::ptr::null_mut() };
    if !win_fill(&mut (*(lang as *mut JsLang)).0, o) {
        return std::ptr::null_mut();
    }
    win_at(o, n, code).unwrap_or(std::ptr::null_mut())
}

/// `ElemLeaf::fill` of [`Lang::JIT_LEAF_ELEM`], for typed arrays.
#[cfg(feature = "jit")]
unsafe extern "C" fn leaf_fill(lang: *mut u8, word: u64) {
    let v = std::mem::ManuallyDrop::new(crate::value::value_from_words(super::emit::TAG_OBJ.into(), word));
    if let Value::Obj(o) = &*v {
        crate::builtins::typedarray::win_fill(&mut (*(lang as *mut JsLang)).0, o);
    }
}

/// `ElemLeaf::get` of [`Lang::JIT_LEAF_ELEM`]: element `n` of the ordinary object, array or typed
/// array at `obj`.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn leaf_elem(lang: *mut u8, obj: *const u8, n: f64, code: u32) -> u64 {
    use crate::builtins::typedarray::{win_fill, win_is, win_read};
    use crate::value::PackedValue;
    use lumen_vm::value::PackSpec;
    let hole = <crate::value::JsPack as PackSpec>::HOLE;
    let Value::Obj(o) = &*(obj as *const Value) else { return hole };
    let any = code == lumen_vm::bytecode::jit::ElemLeaf::ANY;
    if !(any && o.try_borrow().is_ok_and(|b| b.ic_plain.get())) {
        if !win_fill(&mut (*(lang as *mut JsLang)).0, o) || !(any || win_is(o, code)) {
            return hole;
        }
        return win_read(o, n).map_or(hole, |v| PackedValue::pack(v).bits());
    }
    leaf_plain(lang, obj, n)
}

/// `ElemLeaf::plain` of [`Lang::JIT_LEAF_ELEM`]: element `n` of the ordinary object or array at
/// `obj`.
#[cfg(feature = "jit")]
unsafe extern "C" fn leaf_plain(lang: *mut u8, obj: *const u8, n: f64) -> u64 {
    use lumen_vm::value::PackSpec;
    use std::io::Write;
    let hole = <crate::value::JsPack as PackSpec>::HOLE;
    let Value::Obj(o) = &*(obj as *const Value) else { return hole };
    if let Some(k) = crate::eval::array_index(n) {
        return leaf_data(o, |props| props.find_index(k));
    }
    if crate::builtins::quick::lacks_number(&(*(lang as *mut JsLang)).0, o) {
        return crate::value::PackedValue::pack(Value::Undefined).bits();
    }
    if !(-1e9..0.0).contains(&n) || n.fract() != 0.0 {
        return hole;
    }
    let mut text = [0u8; 12];
    let mut rest = &mut text[..];
    if write!(rest, "{}", n as i32).is_err() {
        return hole;
    }
    let len = 12 - rest.len();
    let Ok(name) = std::str::from_utf8(&text[..len]) else { return hole };
    leaf_data(o, |props| props.get(name))
}

// The IC layouts agree: a JS property site's ways are a shared IC slot's.
const _: () = assert!(lumen_vm::bytecode::IC_WAYS == crate::bytecode::PROP_IC_WAYS);

/// `FieldNum::key`: the key constant names `length`.
#[cfg(feature = "jit")]
fn length_key(proto: *const u8, k: usize) -> bool {
    // SAFETY: the shared JIT passes a prototype of this language.
    let p = unsafe { &*(proto as *const lumen_vm::bytecode::Proto<JsLang>) };
    field_text(p, k) == Some("length")
}

/// The name constant `k` of `p` gives a field (see [`JsLang::field_name`]).
#[cfg(feature = "jit")]
pub(crate) fn field_text(p: &lumen_vm::bytecode::Proto<JsLang>, k: usize) -> Option<&str> {
    match p.consts.get(k)? {
        Value::Num(n) => p.data.chunk().names.get(*n as usize).map(|s| &**s),
        Value::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

/// Whether the `arguments` of the function `p` have it as their `callee`.
#[cfg(feature = "jit")]
fn names_function(p: &lumen_vm::bytecode::Proto<JsLang>) -> bool {
    p.data.ir.as_ref().is_some_and(|ir| crate::interpreter::names_callee(&ir.func))
}

/// Where an object of variant `c` keeps the payload of its `Callable`, past the object's handle
/// pointer: (the payload, the `Callable` byte, that byte for the variant).
#[cfg(feature = "jit")]
fn callable_layout(c: &crate::value::Callable, payload: *const u8) -> (i32, i32, u8) {
    let base = c as *const crate::value::Callable as usize;
    // SAFETY: `Callable` is `repr(u8)`, so its first byte is the variant.
    let kind = unsafe { *(base as *const u8) };
    let call = crate::value::GC_VALUE_OFFSET + std::mem::offset_of!(crate::value::Object, call);
    ((call + (payload as usize - base)) as i32, call as i32, kind)
}

/// [`callable_layout`] of a bound function: the pointer to what it has bound, and where that has the pointer
/// to its arguments and their number.
#[cfg(feature = "jit")]
pub(super) fn bound_layout() -> ((i32, i32, u8), (i32, i32)) {
    static AT: std::sync::OnceLock<((i32, i32, u8), (i32, i32))> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let c = crate::value::Callable::bound(crate::value::Object::new_bare(None), Value::Undefined, vec![Value::Null; 3]);
        let crate::value::Callable::Bound(v) = &c else { unreachable!() };
        let args = std::ptr::from_ref(&v.args).cast::<usize>();
        // SAFETY: a boxed slice is a pointer and a length, in an order that the language does not promise.
        let swapped = unsafe { *args } == v.args.len();
        let at = std::mem::offset_of!(crate::value::BoundCallable, args) as i32;
        let word = std::mem::size_of::<usize>() as i32;
        (callable_layout(&c, std::ptr::from_ref(v).cast()), if swapped { (at + word, at) } else { (at, at + word) })
    })
}

/// [`callable_layout`] of a cell: its value word.
#[cfg(feature = "jit")]
fn cell_layout() -> (i32, i32, u8) {
    static AT: std::sync::OnceLock<(i32, i32, u8)> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let c = crate::value::Callable::Cell(crate::value::PackedValue::pack(Value::Undefined));
        let crate::value::Callable::Cell(v) = &c else { unreachable!() };
        callable_layout(&c, v as *const _ as *const u8)
    })
}

/// [`callable_layout`] of a typed array: the pointer to what it remembers of its elements.
#[cfg(feature = "jit")]
pub(super) fn view_layout() -> (i32, i32, u8) {
    static AT: std::sync::OnceLock<(i32, i32, u8)> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let c = crate::value::Callable::View(Box::new(crate::builtins::typedarray::TaWin::empty()));
        let crate::value::Callable::View(v) = &c else { unreachable!() };
        callable_layout(&c, v as *const _ as *const u8)
    })
}

/// [`callable_layout`] of a Map or Set: the pointer to its entries.
#[cfg(feature = "jit")]
pub(super) fn entries_layout() -> (i32, i32, u8) {
    static AT: std::sync::OnceLock<(i32, i32, u8)> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let none = crate::builtins::collection_data::CollectionData::default();
        let c = crate::value::Callable::Entries(none.into());
        let crate::value::Callable::Entries(v) = &c else { unreachable!() };
        callable_layout(&c, v as *const _ as *const u8)
    })
}

#[cfg(feature = "jit")]
pub(super) fn cell_offset() -> i32 {
    cell_layout().0
}

#[cfg(feature = "jit")]
fn cell_kind() -> (i32, u8) {
    let (_, at, kind) = cell_layout();
    (at, kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_and_objects_are_copied_by_their_count() {
        let object = || Value::Obj(crate::value::Object::new_cell(Value::Num(1.0)));
        for v in [object(), Value::str("some text")] {
            assert!(tag(&v) >= FIRST_COUNTED);
            // The last handle takes more to give back.
            assert!(!JsLang::loose(&v));
            // SAFETY: a text or an object.
            let owners = || unsafe { count(&v) }.get();
            let before = owners();
            assert!(JsLang::share(&v) && JsLang::share(&v) && owners() == before + 2);
            assert!(JsLang::loose(&v));
            JsLang::give_back(&v);
            JsLang::give_back(&v);
            assert_eq!(owners(), before);
        }
        let (x, y) = (object(), object());
        assert_eq!((JsLang::same_quick(&x, &x), JsLang::same_quick(&x, &y)), (Some(true), Some(false)));
    }

    #[test]
    fn other_values_are_left_to_the_general_way() {
        for v in [Value::Undefined, Value::Null, Value::Bool(true), Value::Num(2.0)] {
            assert!(tag(&v) <= LAST_PLAIN && JsLang::loose(&v) && JsLang::share(&v));
        }
        let (x, y) = (Value::str("same"), Value::str("same"));
        assert_eq!(JsLang::same_quick(&x, &y), None);
        assert_eq!(JsLang::same_quick(&Value::Num(f64::NAN), &Value::Num(f64::NAN)), None);
        assert_eq!(JsLang::same_quick(&Value::Bool(true), &Value::Bool(false)), Some(false));
        assert_eq!(JsLang::same_quick(&Value::Null, &Value::Undefined), Some(false));
    }
}

#[cfg(feature = "compiler")]
impl JsLang {
    /// Make a call of an op that says what it does by the function that does the same ([`super::super::walk::body`]),
    /// if there is one for its callback. Without one it gives the receiver for the native.
    fn stand_in(
        &mut self, th: &mut JsThread, call: &NativeCall, takes: lumen_vm::bytecode::BodyCall, this: Value,
    ) -> (Value, Option<Result<Value, Abrupt>>) {
        let args = th.args(call);
        if args.len() != usize::from(takes.args) || self.0.vm_shared.construct_next {
            return (this, None);
        }
        let (callee, callback) = (th.slot(call.func), &args[usize::from(takes.callback)]);
        // What a stand-in does not do itself is a call of the native, for the receiver that it has.
        if let Some(frame) = th.frames().next().filter(|f| super::super::walk::is_walk(&f.proto.data)) {
            return (th.slot(frame.func - 1).clone(), None);
        }
        let Some(op) = self.0.op_info_of(callee).map(|op| op.desc) else { return (this, None) };
        let Some(stand) = super::super::walk::body(&mut self.0, op, callback, &this) else { return (this, None) };
        let mut args = args.to_vec();
        args.push(callee.clone());
        #[cfg(feature = "jit")]
        if let Some(c) = callback.as_obj().and_then(super::direct_closure) {
            th.note_stand_in(&stand, &c.proto);
        }
        let result = if self.0.depth >= self.0.depth_limit {
            self.0.call(stand, this, &args)
        } else {
            super::call_direct(&mut self.0, &stand, &this, &mut args)
        };
        (Value::Undefined, Some(result))
    }
}
