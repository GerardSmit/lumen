//! What there is to find in a function for the emitters: names, fields and objects, as they are when the
//! function is looked at on the engine's thread. All units with the function share it.

use std::cell::Cell;
use std::sync::Arc;

use lumen_vm::bytecode::jit::{CopiedFrom, Given, Known, Pin};
use lumen_vm::bytecode::{Insn, Op};

use super::instances::Family;
use super::{in_cell, in_function, in_list, in_object, object_of, telling, word_of, JsProto, Placed};
use crate::bytecode::shared::emit::records::grown_room;
use crate::bytecode::shared::emit::{TAG_NUM, TAG_STR};
use crate::bytecode::shared::lang::{field_text, JsLang};
use crate::bytecode::shared::Literal;
use crate::bytecode::{IcState, NameHolder, NameState, IC_ABSENT, IC_CREATE, IC_EMPTY, IC_GETTER};
use crate::fasthash::FastMap;
use crate::interpreter::Interp;
use crate::value::{facts, jit_shared_shape, Gc, Kinds, PackedValue, Seen, Specimen, Value, SHAPE_PLACE};

/// `Lang::JitLook`.
#[derive(Default)]
pub struct Look {
    /// What it rests on.
    pub(super) given: Option<Arc<Given<JsLang>>>,
    /// The prototype of arrays.
    pub(super) array_word: u64,
    /// The arrays of the realm have the shape [`PLAIN_ARRAY_SHAPE`](crate::value::PLAIN_ARRAY_SHAPE).
    plain_arrays: bool,
    /// By pc.
    pub(super) names: FastMap<usize, Name>,
    /// The caches that those are from.
    caches: Vec<(u32, NameState)>,
    /// By object and constant.
    pub(super) fields: FastMap<(u64, usize), Known>,
    /// The strings of names, by constant.
    keys: FastMap<usize, (u64, Pin)>,
    /// The tag of the receivers that the read at a pc saw and what it reads from them.
    pub(super) kinds: FastMap<usize, (u8, Known)>,
    /// By the shapes of all receivers that the read at a pc saw, what it reads from them.
    sorts: FastMap<usize, Vec<(u32, Known)>>,
    /// By the word of a cell.
    pub(super) cells: Vec<(u64, Known)>,
    /// By the word of a class, the prototype that `instanceof` looks for.
    pub(super) classes: Vec<(u64, Known)>,
    /// What `jit_shared_shape` gives, by id.
    pub(super) shapes: Vec<(u32, (usize, u32))>,
    /// What there is to know of the values of properties, by the shape without its place and the slot.
    pub(super) seen: Vec<((u32, u32), Seen)>,
    /// How to place the objects of a literal, by its template or pattern, and lists, by their length and whether they
    /// grew to that.
    pub(super) records: Vec<(usize, Option<Arc<Placed>>)>,
    pub(super) lists: Vec<((usize, bool), Option<Arc<Placed>>)>,
    /// How to place cells, once that was looked at.
    pub(super) cell: Option<Option<Arc<Placed>>>,
    pub(super) functions: Vec<Made>,
    /// The objects of the constructors that are called.
    pub(super) families: Vec<Arc<Family>>,
    /// Those that have the prototype of literals.
    pub(super) ordinary: Option<Arc<Family>>,
    /// What an instruction copied the properties of, by its inline cache.
    pub(super) copied: FastMap<usize, Vec<CopiedFrom>>,
    /// The names that are read, by the words of their strings, with a constant each, and whether an object
    /// had none such.
    pub(super) reads: Vec<(u64, usize, bool)>,
    /// Those that objects of a prototype were given, by the address of that.
    pub(super) stores: Vec<(usize, u64, usize)>,
}

/// The functions of a prototype that one of its instructions makes.
pub(super) struct Made {
    /// Which of its functions.
    pub child: usize,
    /// What [`crate::bytecode::shared::is_placed`] told of it.
    how: Option<bool>,
    pub placed: Option<Arc<Placed>>,
}

/// A name whose cache held (see [`crate::bytecode::NameProof`]).
pub(super) struct Name {
    pub anchor: usize,
    /// The scopes do not change, for all that is taken for given, but for those whose generations `gens`
    /// has.
    pub given: bool,
    pub gens: Vec<(usize, u32)>,
    pub pin: Pin,
    pub of: Named,
}

pub(super) enum Named {
    Global { env: usize, shape: u32, slot: u32, steady: Option<Known> },
    /// The value at `at`; `word` when it is expected to stay: it does unless the binding can be `assigned`.
    Binding { at: usize, word: Option<u64>, assigned: bool },
}

impl Look {
    pub(crate) fn new(i: &Interp, given: Arc<Given<JsLang>>) -> Look {
        let array_word = PackedValue::bits_of(&Value::Obj(i.array_proto.clone()));
        let plain_arrays = crate::value::arrays_start_from(&i.array_proto);
        Look { given: Some(given), array_word, plain_arrays, ..Look::default() }
    }

    pub(in crate::bytecode::shared::emit) fn at<'a>(look: *const u8) -> &'a Look {
        // SAFETY: the shared JIT passes the language's look, which outlives the walk through a function.
        unsafe { &*look.cast() }
    }

    /// Whether the names of `p`, in which this was found, and the functions that it makes are what they were.
    pub(crate) fn still(&self, i: &Interp, p: &JsProto) -> bool {
        self.caches.iter().all(|(c, state)| p.data.chunk().name_state(*c) == *state)
            && self.functions.iter().all(|f| crate::bytecode::shared::is_placed(i, &p.protos[f.child]) == f.how)
    }

    /// Look at how cells are placed.
    pub(crate) fn look_cells(&mut self) {
        self.cell.get_or_insert_with(|| Placed::new(Specimen::of_cell()?, in_cell));
    }

    /// Look at how the functions `child` of `p` are placed.
    pub(crate) fn look_functions(&mut self, i: &Interp, p: &JsProto, child: usize) {
        if self.functions.iter().any(|f| f.child == child) {
            return;
        }
        let (code, how) = (&p.protos[child], crate::bytecode::shared::is_placed(i, &p.protos[child]));
        let like = crate::bytecode::shared::like_functions(i, code);
        self.functions.push(Made { child, how, placed: like.and_then(|like| Placed::new(like, in_function)) });
    }

    /// Look at the object that the instruction `insn` of `p` makes, if it makes one that can be placed.
    pub(crate) fn look_made(&mut self, i: &Interp, p: &JsProto, insn: &Insn) {
        use crate::ir::runtime::code;
        match insn.opcode() {
            code::NEW_RECORD => {
                let Some(t) = p.data.ir.as_ref().and_then(|f| f.templates.get(insn.aux as usize)) else { return };
                let at = std::ptr::from_ref(t) as usize;
                if self.records.iter().all(|r| r.0 != at) {
                    let props = i.plain_template(&t.props, &t.keys);
                    let all = props.named_len() == t.keys.len();
                    let like = if all { Specimen::of_record(&i.object_proto, props) } else { None };
                    let given = self.given.as_ref();
                    let flag = given.and_then(|given| given.flag());
                    self.records.push((at, like.and_then(|like| Placed::told(like, in_object, flag))));
                }
            }
            code::NEW_LITERAL if insn.b() == 1 => {
                let literal = p.data.ir.as_ref().and_then(|f| f.literals.get(insn.aux as usize));
                let Some(Literal::Pattern(pattern)) = literal else { return };
                let at = std::ptr::from_ref(&**pattern) as usize;
                let Some(compiled) = pattern.compiled.get().filter(|_| self.records.iter().all(|r| r.0 != at)) else { return };
                let make = || i.new_regexp(compiled.clone()).as_obj().cloned().expect("an object");
                self.records.push((at, Specimen::of_pattern(compiled, make).and_then(|like| Placed::new(like, in_object))));
            }
            code::NEW_COPY | code::COPY_FIELDS => self.look_copied(i, p, insn.aux as usize),
            code::NEW_LIST => self.look_list(i, insn.c()),
            // The steps over entries make pairs.
            code::ITERATE => self.look_list(i, 2),
            _ => {}
        }
    }

    /// Look at how arrays of `len` elements are placed, and what those become that get a few more.
    pub(super) fn look_list(&mut self, i: &Interp, len: usize) {
        let mut look = |len: usize, grown: bool| {
            if self.lists.iter().all(|l| l.0 != (len, grown)) {
                let room = if grown { grown_room(len) } else { 0 };
                let like = Specimen::of_list(&i.array_proto, len, room);
                self.lists.push(((len, grown), like.and_then(|like| Placed::new(like, in_list))));
            }
        };
        look(len, false);
        (len + 1..=grown_room(0)).for_each(|more| look(more, true));
    }

    /// Look at the name the instruction `insn` at `pc` of `p` reads or writes; the word it reads if
    /// that is expected to stay.
    pub(crate) fn look_name(&mut self, i: &Interp, p: &JsProto, pc: usize, insn: &Insn) -> Option<u64> {
        let given = self.given.clone()?;
        let Value::Num(op) = p.consts.get(insn.k())? else { return None };
        let chunk = p.data.chunk();
        let (name, c) = chunk.name_op(*op as usize);
        if self.caches.iter().all(|cache| cache.0 != c) {
            self.caches.push((c, chunk.name_state(c)));
        }
        let proof = chunk.name_proof(c)?;
        let (of, word) = match proof.holder {
            NameHolder::Global { env, shape, slot } => {
                let writes = insn.op() == Some(Op::SetGlobal);
                let steady = facts::property(&i.global, chunk.name_text(name), slot as usize, writes, &given);
                if writes {
                    i.global.try_borrow().ok()?.props.open_slot(slot as usize);
                }
                (Named::Global { env, shape, slot, steady }, steady.and_then(word_of))
            }
            NameHolder::Binding { at, import } => {
                // SAFETY: the proof holds now. A binding stays initialized.
                let b = unsafe { &*at };
                if !b.initialized {
                    return None;
                }
                let assigned = b.mutable && !import;
                if assigned && insn.op() == Some(Op::SetGlobal) {
                    // SAFETY: as above; only a mark is set, which nothing holds a reference to.
                    unsafe { (*at.cast_mut()).note_assigned() };
                }
                let stays = !b.mutable || assigned && !b.varies() && matches!(b.value, Value::Obj(_));
                let word = stays.then(|| PackedValue::bits_of(&b.value));
                if word.is_some() {
                    given.keep(b.value.clone());
                }
                (Named::Binding { at: std::ptr::from_ref(&b.value) as usize, word, assigned }, word)
            }
        };
        let (mut rests, mut gens) = (false, Vec::new());
        for scope in &proof.scopes {
            let s = scope.try_borrow().ok()?;
            if given.flag().is_some_and(|flag| s.vars.rely(flag)) {
                rests = true;
            } else {
                gens.push((s.vars.generation_ptr() as usize, s.vars.generation()));
            }
        }
        // Only its count is for other threads.
        #[allow(clippy::arc_with_non_send_sync)]
        let pin = Arc::new(proof.pin);
        self.names.insert(pc, Name { anchor: proof.anchor, given: rests, gens, pin, of });
        word
    }

    /// Look at the field that constant `k` of `p` names, of `object`: what is expected to stay of it.
    pub(crate) fn look_field(&mut self, object: u64, p: &JsProto, k: usize) -> Option<Known> {
        let known = facts::lookup(&object_of(object)?, field_text(p, k)?, self.given.as_ref()?)?;
        self.fields.insert((object, k), known);
        Some(known)
    }

    /// Look at the class in the word `class`, which `instanceof` gets.
    pub(crate) fn look_class(&mut self, i: &Interp, class: u64) {
        let (Some(given), Some(of)) = (&self.given, object_of(class)) else { return };
        let key = crate::builtins::well_known_key(i, "hasInstance");
        if let Some(proto) = key.and_then(|key| facts::class(&of, &i.function_proto, &key, given)) {
            self.classes.push((class, proto));
        }
    }

    /// Look at the variable in the cell of the word `cell`; the word it holds if that is expected to stay.
    pub(crate) fn look_cell(&mut self, cell: u64) -> Option<u64> {
        let known = facts::variable(&object_of(cell)?, self.given.as_ref()?)?;
        self.cells.push((cell, known));
        word_of(known)
    }

    /// The code writes the variable in that cell.
    pub(crate) fn write_cell(&mut self, cell: u64) {
        if let Some(cell) = object_of(cell) {
            facts::varies(&cell);
        }
    }

    /// Look at the shapes of the objects that got the property that constant `k` names at the site with
    /// `ways`.
    pub(crate) fn look_shapes<'a>(&mut self, i: &Interp, k: usize, ways: impl Iterator<Item = &'a Cell<IcState>>) {
        let name = self.keys.get(&k).map(|key| key.0);
        for st in ways.map(Cell::get).filter(|st| st.depth == IC_CREATE) {
            let proto = st.slot as usize | (st.mid2_shape as u64).checked_shl(32).unwrap_or(0) as usize;
            // Literals that get more properties.
            if proto == Gc::as_ptr(&i.object_proto) as usize {
                self.look_ordinary(i);
            }
            self.stores.extend(name.map(|name| (proto, name, k)));
            for id in [st.recv_shape, st.holder_shape] {
                if self.shapes.iter().all(|s| s.0 != id) {
                    self.shapes.extend(crate::value::jit_shared_shape(id).map(|shape| (id, shape)));
                }
            }
        }
    }

    /// Look at the values of the properties that the `ways` of a site find or add.
    pub(crate) fn look_values<'a>(&mut self, ways: impl Iterator<Item = &'a Cell<IcState>>) {
        for way in ways.map(Cell::get) {
            let (shape, slot) = match way.depth {
                0 => (way.recv_shape, Some(way.slot)),
                IC_CREATE => (way.holder_shape, jit_shared_shape(way.holder_shape).and_then(|(_, count)| count.checked_sub(1))),
                _ => continue,
            };
            let Some(slot) = slot.filter(|_| telling(shape)) else { continue };
            let at = (shape & !SHAPE_PLACE, slot);
            if self.seen.iter().all(|seen| seen.0 != at) {
                let flag = self.given.as_ref().and_then(|given| given.flag());
                // Nobody asks what values the objects of a shape of their own have.
                self.seen.push((at, Seen::at(at.0, slot, flag).unwrap_or(Seen::ANY)));
            }
        }
    }

    /// Look at the string of the name that constant `k` is, which `of` makes.
    pub(crate) fn look_key(&mut self, k: usize, of: impl FnOnce() -> Option<(u64, Pin)>) {
        if !self.keys.contains_key(&k) {
            if let Some(key) = of() {
                self.keys.insert(k, key);
            }
        }
    }

    pub(super) fn key(&self, k: usize) -> Option<&(u64, Pin)> {
        self.keys.get(&k)
    }

    /// Look at the read of field `k` at `pc` of `p`, whose cache has `ways`: all it saw unless they are `full`.
    pub(crate) fn look_kind<'a>(
        &mut self, i: &Interp, p: &JsProto, (pc, k): (usize, usize), ways: impl Iterator<Item = &'a Cell<IcState>>, full: bool,
    ) {
        let ways: Vec<IcState> = ways.map(Cell::get).filter(|way| way.depth != IC_EMPTY).collect();
        let (first, count, missed) = (ways.first().copied(), ways.len(), ways.iter().any(|way| way.depth == IC_ABSENT));
        // Literals without such a property.
        if missed {
            self.look_ordinary(i);
        }
        if !full {
            if let Some(all) = field_text(p, k).and_then(|name| self.by_shape(name, &ways)).filter(|all| !all.is_empty()) {
                self.sorts.insert(pc, all);
            }
        }
        if let Some(name) = self.keys.get(&k).map(|key| key.0) {
            match self.reads.iter_mut().find(|read| read.0 == name) {
                Some(read) => read.2 |= missed,
                None => self.reads.push((name, k, missed)),
            }
        }
        let Some(given) = &self.given else { return };
        let Some(first) = first.filter(|way| way.depth == 0 && count == 1) else { return };
        for (tag, proto) in [(TAG_STR, &i.string_proto), (TAG_NUM, &i.number_proto)] {
            let name = field_text(p, k);
            let at = {
                let Ok(b) = proto.try_borrow() else { return };
                if b.props.shape() != first.recv_shape || !b.is_plain(Kinds::PLAIN) {
                    continue;
                }
                name.filter(|n| *n != "length" && !n.as_bytes().first().is_none_or(u8::is_ascii_digit)).and_then(|n| b.props.slot_of(n))
            };
            if let Some(read) = name.zip(at).and_then(|(name, at)| facts::property(proto, name, at, false, given)) {
                self.kinds.insert(pc, (tag, read));
            }
            return;
        }
    }

    /// What reading `name` gives of the objects of the `ways`, by their shapes, when all of them inherit it, or
    /// that they have none such, and that is expected to stay.
    fn by_shape(&self, name: &str, ways: &[IcState]) -> Option<Vec<(u32, Known)>> {
        let given = self.given.as_ref().filter(|given| given.flag().is_some())?;
        let read = |way: &IcState| {
            let inherits = match way.depth {
                IC_ABSENT => true,
                depth => depth < 0x80 && depth & !IC_GETTER != 0,
            };
            if inherits && self.plain_arrays && way.recv_shape == crate::value::PLAIN_ARRAY_SHAPE {
                return Some((way.recv_shape, of_arrays(self.array_word, name, given)?));
            }
            if !inherits || !telling(way.recv_shape) {
                return None;
            }
            let known = match crate::value::told_proto(way.recv_shape)? {
                Some(proto) => facts::lookup(&proto, name, given)?,
                None => Known::Word(PackedValue::bits_of(&Value::Undefined)),
            };
            Some((way.recv_shape, known))
        };
        ways.iter().map(read).collect()
    }

    /// `Lang::jit_sorts`.
    pub(crate) fn sorts(&self, pc: usize) -> &[(u32, Known)] {
        self.sorts.get(&pc).map_or(&[], |all| all)
    }

    /// The word that reading `name` of an array is expected to give.
    pub(crate) fn array_reads(&self, name: &str) -> Option<Known> {
        of_arrays(self.array_word, name, self.given.as_ref()?)
    }
}

/// What there is to know of the property `name` of the prototype of arrays, which has the word `proto`.
pub(super) fn of_arrays(proto: u64, name: &str, given: &Given<JsLang>) -> Option<Known> {
    let of: Gc = object_of(proto)?;
    let plain = name != "length" && !name.as_bytes().first().is_none_or(u8::is_ascii_digit);
    let slot = of.try_borrow().ok()?.props.slot_of(name).filter(|_| plain)?;
    facts::property(&of, name, slot, false, given)
}
