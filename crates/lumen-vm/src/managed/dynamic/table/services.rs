//! The table services of compiled code.
use alloc::vec;
use super::cursor::Yield;
use super::known::Found;
use super::super::library::objects::{add_own, get_own, set_own};
use super::*;

/// `r[b][r[c]]` where the key is no text that names an own field.
#[inline(never)]
fn get_index(ctx: &Context, r: &Regs, a: u32, b: u32, c: u32, imm: u32) -> Res<()> {
    let found = r.peek(b, |on| r.peek(c, |key| {
        if !key.is_text() { return ctx.t_item(on, key).or_else(|| ctx.t_entry(on, key)).or_else(|| ctx.t_index_field(on, key)); }
        // The entry point already tried text fields for unnamed keys.
        // Such keys have no per-name hint to inspect.
        if key.word().aux >> abi::TEXT_NAME_SHIFT == 0 { return ctx.t_entry(on, key); }
        if let Some(found) = ctx.t_named_entry(on, key, imm) {
            ctx.t_keep_indexed(on, key);
            return Some(found);
        }
        ctx.t_text_field(on, key).or_else(|| ctx.t_entry(on, key))
    }));
    let value = match found {
        Some(v) => v,
        None => {
            let (on, key) = (r.get(b), r.get(c));
            let value = ctx.get(&on, &key)?;
            if key.is_text() { ctx.t_keep_indexed(&on, &key); }
            value
        }
    };
    r.set(a, value);
    Ok(())
}

/// Likewise `r[b][r[c]] = r[a]`.
#[inline(never)]
fn set_index(ctx: &Context, r: &Regs, a: u32, b: u32, c: u32) -> Res<()> {
    let stored = r.peek(b, |on| r.peek(c, |key| r.peek(a, |v| {
        if key.is_text() { return ctx.t_set_named_entry(on, key, v) || ctx.t_set_entry(on, key, v); }
        if let Some(name) = ctx.t_number_name(on, key) { return ctx.t_set_text_field(on, &name, v); }
        ctx.t_set_item(on, key, v) || ctx.t_set_entry(on, key, v)
    })));
    if stored { Ok(()) } else { ctx.set(&r.get(b), r.get(c), r.get(a)) }
}

fn slice_args(ctx: &Context, r: &Regs, first: u32) -> Res<(Option<i64>, Option<i64>, i64)> {
    let operand = |i: u32| -> Res<Option<i64>> {
        let v = r.get(first + i);
        if v.is_nil() { Ok(None) } else { ctx.to_int(&v).map(Some) }
    };
    let step = operand(2)?.unwrap_or(1);
    if step == 0 { return ctx.raise(abi::DOMAIN); }
    Ok((operand(0)?, operand(1)?, step))
}

fn requested_site(r: &Regs, scratch: u32) -> Option<usize> {
    if scratch == 0 { return None; }
    let request = r.word(scratch);
    if request.aux == 0 || request != Word::field_site(request.aux) { return None; }
    Some((request.aux - 1) as usize)
}

/// A site learns the slot only from a plain own lookup. The shape and
/// record have the same lifetime. Never cache the slots pointer itself.
fn fill_site(ctx: &Context, r: &Regs, scratch: u32, found: Option<(u64, u32)>) {
    if scratch == 0 { return; }
    let site = requested_site(r, scratch);
    // Older bodies keep the scratch reply in process-wide storage. A
    // canonical miss prevents a shape address escaping the open context.
    r.set(scratch, Value::NIL);
    let Some(site) = site else { return };
    let (shape, slot) = match found {
        Some((shape, abi::LENGTH_SLOT)) if shape & 1 != 0 => (shape, abi::LENGTH_SLOT),
        Some((shape, slot)) if shape != 0 && shape & 1 == 0 && slot < abi::MAX_FIELDS as u32 => (shape, slot + 1),
        _ => {
            // Clear any previous hit without allocating a record for a miss.
            if ctx.state().methods.borrow().get(site).is_none_or(|s| s.slot == 0) { return; }
            (0, 0)
        }
    };
    keep_layout(ctx, site, shape, slot, None);
}

pub(super) fn keep_layout(ctx: &Context, site: usize, shape: u64, slot: u32, key: Option<&Value>) {
    let mut entry = MethodSite { shape, slot, function: key.cloned().unwrap_or_default(), ..MethodSite::default() };
    // Keep distinct layouts in recency order on a service lookup.
    // The additional words are always NIL, so their integer fields can
    // hold shape identities without retaining a property or an owner.
    if (1..=abi::MAX_FIELDS as u32).contains(&slot) {
        if let Some(old) = ctx.state().methods.borrow().get(site) {
            if old.shape != 0 && old.shape & 1 == 0 && (1..=abi::MAX_FIELDS as u32).contains(&old.slot)
                && old.proto.is_nil() && matches!(old.changes, 0 | abi::MULTI_SLOT)
                && key.map_or_else(|| old.function.is_nil(), |name| old.function.word() == name.word()) {
                let more = old.changes == abi::MULTI_SLOT;
                let pairs = [
                    (old.shape, old.slot), (old.key, old.passes.saturating_sub(1)),
                    (old.function.word().bits, old.function.word().aux),
                    (old.proto.word().bits, old.proto.word().aux),
                ];
                let mut keep = pairs.into_iter().take(if more { 4 } else { 2 })
                    .filter(|&(id, n)| id != shape && id != 0 && id & 1 == 0 && (1..=abi::MAX_FIELDS as u32).contains(&n));
                if let Some((id, n)) = keep.next() {
                    (entry.key, entry.passes) = (id, n + 1);
                }
                // A named index retains the guarded key, leaving the
                // two ordinary layout fields available to it.
                for (word, (bits, aux)) in [&mut entry.function, &mut entry.proto].into_iter()
                    .zip(keep.take(if key.is_some() { 0 } else { 2 })) {
                    *word = Value::plain(Word { tag: abi::NIL, aux, bits });
                    entry.changes = abi::MULTI_SLOT;
                }
            }
        }
    }
    ctx.install_method(site, entry);
}

/// The values of the open result window, which a consumer takes.
fn take_pack(ctx: &Context, into: &mut Vec<Value>) -> Res<()> {
    let pack = core::mem::take(&mut *ctx.state().pack.borrow_mut());
    for v in pack { ctx.push(into, v)?; }
    Ok(())
}

impl Context {
    /// The shape of the layout constant `index`, one for the program. The program keeps it until
    /// it ends, so compiled code may name it by its address.
    fn t_layout_shape(&self, index: u32) -> Res<alloc::rc::Rc<Shape>> {
        let layouts = &self.state().layouts;
        if let Some(Some(shape)) = layouts.borrow().get(index as usize) { return Ok(shape.clone()); }
        let mut names = self.t_layout_names(index)?;
        let declared = match names.pop_if(|last| last.table_kind().is_some()) {
            Some(types) => self.t_declared(&types)?,
            None => Default::default(),
        };
        if names.len() > abi::MAX_FIELDS { return self.detail(abi::TYPE, "a layout has too many fields"); }
        let mut kept = layouts.borrow_mut();
        let at = index as usize;
        let len = kept.len();
        let room = len > at || kept.try_reserve(at + 1 - len).is_ok();
        let shape = alloc::rc::Rc::new(Shape::layout(names.into_boxed_slice(), room).declaring(declared));
        if room {
            if kept.len() <= at { kept.resize(at + 1, None); }
            kept[at] = Some(shape.clone());
        }
        Ok(shape)
    }

    /// The declared types a layout constant ends with.
    fn t_declared(&self, types: &Value) -> Res<alloc::boxed::Box<[Declared]>> {
        let listed = types.read_table(|t| t.items.to_vec()).unwrap_or_default();
        let mut declared = Vec::new();
        self.try_storage(|| declared.try_reserve_exact(listed.len()).ok())?;
        declared.extend(listed.iter().map(|ty| match ty.as_index() {
            Some(tag) if tag == i64::from(abi::TEXT) => Declared::Text,
            Some(tag) => Declared::Tag(tag as u32),
            None => ty.read_table(|t| Declared::Object(t.items.iter().cloned().collect())).unwrap_or(Declared::Any),
        }));
        Ok(declared.into_boxed_slice())
    }

    /// The value a store into a field that declares `to` leaves there.
    pub(in crate::managed::dynamic) fn t_to_declared(&self, to: &Declared, value: Value) -> Res<Value> {
        let fits = match to {
            Declared::Any => true,
            Declared::Tag(tag) if value.tag() == *tag => true,
            Declared::Tag(tag) => return self.convert(&value, *tag, 0),
            Declared::Text => value.is_text(),
            Declared::Object(names) => self.t_fits_layout(&value, names),
        };
        if fits { Ok(value) } else { self.raise(abi::TYPE) }
    }

    /// Whether `v` is NIL or an instance whose slots start with `names`.
    fn t_fits_layout(&self, v: &Value, names: &[Value]) -> bool {
        v.is_nil() || v.read_table(Table::instance_shape).flatten().is_some_and(|shape| {
            shape.names.len() >= names.len() && names.iter().zip(shape.names.iter()).all(|(x, y)| x.same(y) || self.identical(x, y))
        })
    }

    /// The names a layout constant lists, as the text constants of the module where it has them, so
    /// that a field name of the program is the very value the shape holds.
    fn t_layout_names(&self, index: u32) -> Res<Vec<Value>> {
        let listed = self.constant(index).read_table(|t| t.items.to_vec()).unwrap_or_default();
        let mut names = Vec::new();
        self.try_storage(|| names.try_reserve_exact(listed.len()).ok())?;
        for name in listed {
            let own = self.state().module.constants.iter().find(|c| c.same(&name) || (c.is_text() && self.identical(c, &name))).cloned();
            names.push(own.unwrap_or(name));
        }
        Ok(names)
    }

    /// The slots of an instance of a layout of `shape`, apart from an object.
    #[cfg(test)]
    pub(in crate::managed::dynamic) fn t_born_slots(&self, shape: alloc::rc::Rc<Shape>) -> Res<Fixed> {
        let count = shape.names.len();
        match Fixed::filled(shape, (0..count).map(|_| Value::NIL)) {
            Some(fixed) => Ok(fixed),
            None => self.exhausted(),
        }
    }

    /// A new object of the class `class` that inherits from `proto`, with the slots and flags the
    /// class gives. Without a layout it can take `room` fields before it needs more memory.
    pub(in crate::managed::dynamic) fn t_born(&self, class: &Value, proto: &Value, room: usize) -> Res<Value> {
        let (layout, inherited) = class.read_table(|t| (t.shape(), t.flags & (CLOSED | BOXED))).unwrap_or((None, 0));
        self.t_object_of(layout, proto, inherited, room)
    }

    /// A new object that inherits from `proto`, with the flags `inherited`. The fields a layout declares
    /// exist from birth, so the first store into one only replaces it.
    pub(super) fn t_object_of(&self, layout: Option<alloc::rc::Rc<Shape>>, proto: &Value, inherited: u8, room: usize) -> Res<Value> {
        let mut table = match (&layout, self.t_root(abi::OBJECT)) {
            (Some(shape), _) => {
                let count = shape.names.len();
                let mut table = self.fielded_table(abi::OBJECT, shape, count)?;
                table.fill((0..count).map(|_| Value::NIL));
                table
            }
            (None, Some(root)) => self.fielded_table(abi::OBJECT, root, room)?,
            (None, None) => {
                let mut table = Table::new(abi::OBJECT);
                (table.proto, table.flags) = (proto.clone(), inherited);
                return self.new_table(table);
            }
        };
        table.inherit(proto.clone());
        table.mark(inherited);
        Ok(self.new_fielded(table))
    }
}

service! {
    fn lumen_d1_get_index(ctx, r, a, b, c, imm) {
        // A site keeps where shapes have a name of the program, for which it needs the lookup by that name.
        if let Some(v) = r.peek(c, |key| if key.word().aux >> abi::TEXT_NAME_SHIFT != 0 { None } else { r.peek(b, |on| ctx.t_text_field(on, key)) }) {
            r.set(a, v);
            return Ok(());
        }
        get_index(ctx, &r, a, b, c, imm)
    }

    fn lumen_d1_set_index(ctx, r, a, b, c, imm) {
        if r.peek(b, |on| r.peek(c, |key| r.peek(a, |v| {
            ctx.t_replace_near(on, key, v) || ctx.t_set_shaped_field(on, key, v) || ctx.t_set_text_field(on, key, v)
        }))) {
            return Ok(());
        }
        set_index(ctx, &r, a, b, c)
    }

    fn lumen_d1_get_field(ctx, r, a, b, c, imm) {
        let site = c >> 1;
        if let Some(length) = r.peek(b, |on| ctx.t_text_length(on, ctx.constant(imm))) {
            if site != 0 { r.set(site, Value::NIL); }
            r.set(a, length);
            return Ok(());
        }
        let place = requested_site(&r, site);
        if c & 1 == 0 {
            if let Some(found) = r.peek(b, |on| ctx.t_looked_up(on, imm)) {
                if site != 0 { r.set(site, Value::NIL); }
                let value = match found {
                    Found::Plain(v) => v,
                    found => ctx.t_answer(&r.get(b), found)?,
                };
                r.set(a, value);
                return Ok(());
            }
        }
        if let Some(found) = place.and_then(|place| r.peek(b, |on| ctx.t_known(place, on))) {
            r.set(site, Value::NIL);
            let value = ctx.t_answer(&r.get(b), found)?;
            r.set(a, value);
            return Ok(());
        }
        if let Some((v, found)) = r.peek(b, |on| ctx.t_read_site(on, ctx.constant(imm))) {
            match (place, found) {
                (Some(place), Some(found)) => r.peek(b, |on| ctx.t_keep_slot(on, place, imm, found)),
                (place, None) => r.peek(b, |on| ctx.t_keep_read(place, on, ctx.constant(imm))),
                (None, _) => {}
            }
            r.set(a, v);
            // What the site knows of other shapes stays true.
            if found.is_some() { fill_site(ctx, &r, site, found); } else if site != 0 { r.set(site, Value::NIL); }
            return Ok(());
        }
        if let Some(size) = r.peek(b, |on| ctx.t_size(on, ctx.constant(imm))) {
            if site != 0 { r.set(site, Value::NIL); }
            r.set(a, size);
            return Ok(());
        }
        if c & 1 == 0 {
            // The place only keeps it for the next time: this one has it already.
            r.peek(b, |on| ctx.t_keep_read(place, on, ctx.constant(imm)));
            if let Some(get) = r.peek(b, |on| ctx.t_own_getter(on, ctx.constant(imm))) {
                if site != 0 { r.set(site, Value::NIL); }
                let value = ctx.t_answer(&r.get(b), Found::Getter(get))?;
                r.set(a, value);
                return Ok(());
            }
        }
        #[cfg(all(feature = "aot-buffer", target_pointer_width = "64"))]
        if let Some(index) = requested_site(&r, site) {
            if let Some(record) = r.peek(b, |on| ctx.t_view_length_site(on, ctx.constant(imm))) {
                r.set(site, Value::NIL);
                ctx.install_method(index, record);
                let value = ctx.intrinsic(Intrinsic::Length, vec![r.get(b)])?;
                r.set(a, value);
                return Ok(());
            }
        }
        let length = r.peek(b, |on| ctx.t_library_length(on, ctx.constant(imm)));
        if length.is_some() { fill_site(ctx, &r, site, length.map(|shape| (shape, abi::LENGTH_SLOT))); } else if site != 0 { r.set(site, Value::NIL); }
        let name = ctx.constant(imm).clone();
        let value = ctx.t_read(&r.get(b), &name, c & 1 == 1)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_own(ctx, r, a, b, c, imm) {
        let site = c >> 1;
        let place = requested_site(&r, site);
        let (value, found) = match r.peek(b, |on| ctx.t_own_slot(on, ctx.constant(imm))) {
            Some(found) => found,
            None => (get_own(ctx, &r.get(b), ctx.constant(imm))?, None),
        };
        if let (Some(place), Some(found)) = (place, found) { r.peek(b, |on| ctx.t_keep_slot(on, place, imm, found)); }
        r.set(a, value);
        fill_site(ctx, &r, site, found);
        Ok(())
    }

    fn lumen_d1_set_own(ctx, r, a, b, c, imm) {
        let value = match r.peek(b, |on| ctx.t_store_slot(on, ctx.constant(imm), r.get(a))) {
            Ok(found) => {
                if let Some(site) = requested_site(&r, c) { r.peek(b, |on| ctx.t_keep_slot(on, site, imm, found)); }
                fill_site(ctx, &r, c, Some(found));
                return Ok(());
            }
            Err(value) => value,
        };
        fill_site(ctx, &r, c, None);
        set_own(ctx, &r.get(b), ctx.constant(imm), value).map(drop)
    }

    fn lumen_d1_add_own(ctx, r, a, b, c, imm) {
        let scratch = imm >> 1;
        let site = requested_site(&r, scratch);
        if scratch != 0 { r.set(scratch, Value::NIL); }
        let value = match r.peek(a, |on| r.peek(b, |key| ctx.t_add_step(on, key, r.get(c), site))) {
            Ok(()) => return Ok(()),
            Err(value) => value,
        };
        match ctx.t_add_known(&r.get(a), &r.get(b), value, site) {
            Ok(done) => done,
            Err(value) => add_own(ctx, &r.get(a), &r.get(b), value).map(drop),
        }
    }

    fn lumen_d1_get_kept(ctx, r, a, b, c, imm) {
        let site = (c as usize).checked_sub(1);
        if let Some(v) = site.and_then(|s| r.peek(b, |on| ctx.t_field_for_site(s, on, ctx.constant(imm)))) {
            r.set(a, v);
            return Ok(());
        }
        let value = ctx.t_read(&r.get(b), &ctx.constant(imm).clone(), false)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_called(ctx, r, a, b, c, imm) {
        let site = (c as usize).checked_sub(1);
        if let Some((method, _)) = site.and_then(|s| r.peek(b, |on| ctx.method_at_site(s, on, true))) {
            r.set(a, method);
            return Ok(());
        }
        if let Some(v) = r.peek(b, |on| ctx.t_read_called(site, on, ctx.constant(imm))) {
            r.peek(b, |on| ctx.t_keep_place(on, ctx.constant(imm), false));
            r.set(a, v);
            return Ok(());
        }
        let (on, name) = (r.get(b), ctx.constant(imm).clone());
        if let Some(method) = site.and_then(|s| ctx.t_library_for_site(s, &on, &name)) {
            r.set(a, method);
            return Ok(());
        }
        let site = site.filter(|_| !ctx.rules().has(Rules::FIELD_ROLES));
        let taken = site.is_some_and(|s| ctx.site_taken(s));
        let value = match site.and_then(|s| ctx.t_method_for_site(s, &on, &name)) {
            Some(function) => {
                if taken { ctx.t_keep_read(None, &on, &name); }
                function
            }
            None => {
                ctx.t_keep_place(&on, &name, false);
                ctx.t_read(&on, &name, true)?
            }
        };
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_field(ctx, r, a, b, c, imm) {
        let site = requested_site(&r, c);
        let value = match r.peek(b, |on| ctx.t_add_step(on, ctx.constant(imm), r.get(a), site)) {
            // What the site learned about replacing the field still holds for the shapes it names.
            Ok(()) => { if c != 0 { r.set(c, Value::NIL); } return Ok(()); }
            Err(value) => value,
        };
        let value = match r.peek(b, |on| ctx.t_store_slot(on, ctx.constant(imm), value)) {
            Ok(found) => {
                if let Some(site) = site { r.peek(b, |on| ctx.t_keep_slot(on, site, imm, found)); }
                fill_site(ctx, &r, c, Some(found));
                return Ok(());
            }
            Err(value) => value,
        };
        let value = match r.peek(b, |on| ctx.t_write_site(on, ctx.constant(imm), value)) {
            Ok(found) => {
                fill_site(ctx, &r, c, found);
                if found.is_none() { r.peek(b, |on| ctx.t_keep_place(on, ctx.constant(imm), true)); }
                return Ok(());
            }
            Err(value) => value,
        };
        fill_site(ctx, &r, c, None);
        let (on, name) = (r.get(b), ctx.constant(imm).clone());
        if let Some(setter) = ctx.t_known_setter(&on, imm) { return ctx.t_call_setter(&on, &setter, value); }
        let value = match ctx.t_add_known(&on, &name, value, site) {
            Ok(done) => return done,
            Err(value) => value,
        };
        if let Some(site) = site { ctx.t_keep_setter(site, &on, imm); }
        ctx.set_field(&on, &name, value)?;
        ctx.t_keep_place(&on, &name, true);
        Ok(())
    }

    fn lumen_d1_method(ctx, r, a, b, c, imm) {
        if let Some((method, passes)) = (c != 0).then(|| r.peek(b, |on| ctx.method_at_site(c as usize - 1, on, false))).flatten() {
            r.set(a + 1, if passes { r.get(b) } else { Value::HOLE });
            r.set(a, method);
            return Ok(());
        }
        let name = ctx.constant(imm).clone();
        let receiver = r.get(b);
        // A value without fields of its own finds the methods of its kind, in every language.
        let library = (c != 0).then(|| ctx.t_library_for_site(c as usize - 1, &receiver, &name)).flatten();
        let (function, receiver) = if let Some(method) = library {
            (method, receiver)
        } else if let Some(method) = ctx.t_library_method(&receiver, &name)? {
            (method, receiver)
        } else if ctx.rules().has(Rules::FIELD_ROLES) {
            match ctx.t_plain_method(&receiver, &name)? {
                Some(method) => {
                    if c != 0 { ctx.keep_method(c as usize - 1, &receiver, &method, true, &name, |l, names| l.t_watch_classes(&receiver, names)); }
                    (method, receiver)
                }
                None => {
                    let found = ctx.t_read(&receiver, &name, false)?;
                    if c != 0 { ctx.keep_class_method(c as usize - 1, &receiver, &name, &found); }
                    (found, Value::HOLE)
                }
            }
        } else if c != 0 {
            let found = ctx.t_method_for_site(c as usize - 1, &receiver, &name);
            (match found { Some(f) => f, None => ctx.t_method(&receiver, &name)? }, receiver)
        } else {
            let hinted = ctx.t_read_hinted(&receiver, &name);
            (match hinted { Some(f) => f, None => ctx.t_method(&receiver, &name)? }, receiver)
        };
        r.set(a + 1, receiver);
        r.set(a, function);
        Ok(())
    }

    fn lumen_d1_get_global(ctx, r, a, b, c, imm) {
        if let Some(v) = ctx.known_global(imm) {
            r.set(a, v);
            return Ok(());
        }
        let name = ctx.constant(imm).clone();
        let globals = ctx.state().globals.clone();
        ctx.hint_global(imm);
        match ctx.raw_get(&globals, &name)? {
            Some(v) if v.tag() != abi::HOLE => r.set(a, v),
            Some(_) => return ctx.missing_name(&name),
            None if c == 0 && (ctx.rules().has(Rules::MISSING_THROWS) || ctx.rules().has(Rules::UNBOUND_NAMES_THROW)) => return ctx.missing_name(&name),
            None => r.set(a, Value::NIL),
        }
        Ok(())
    }

    fn lumen_d1_set_global(ctx, r, a, b, c, imm) {
        if let Err(value) = ctx.replace_global(imm, r.get(a)) {
            let name = ctx.constant(imm).clone();
            let globals = ctx.state().globals.clone();
            ctx.raw_set(&globals, name, value)?;
            ctx.hint_global(imm);
        }
        ctx.known_global(imm);
        Ok(())
    }

    fn lumen_d1_delete(ctx, r, a, b, c, imm) {
        let existed = ctx.t_delete(&r.get(a), &r.get(b))?;
        r.set(c, Value::bool(existed));
        Ok(())
    }

    fn lumen_d1_contains(ctx, r, a, b, c, imm) {
        if imm != 0 {
            let has = match ctx.quick_intrinsic(Intrinsic::HasAttribute, &r, &[c, b], None) {
                Some(has) => has?,
                None => ctx.intrinsic_with(Intrinsic::HasAttribute, &[r.get(c), r.get(b)])?,
            };
            r.set(a, has);
            return Ok(());
        }
        let found = ctx.contains(&r.get(c), &r.get(b))?;
        r.set(a, Value::bool(found));
        Ok(())
    }

    fn lumen_d1_slice(ctx, r, a, b, c, imm) {
        if let Some(done) = ctx.t_slice_by_hook(&r.get(b), &r, c, None)? {
            r.set(a, done);
            return Ok(());
        }
        let (start, stop, step) = slice_args(ctx, &r, c)?;
        let value = ctx.t_slice(&r.get(b), start, stop, step)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_slice(ctx, r, a, b, c, imm) {
        if ctx.t_slice_by_hook(&r.get(a), &r, c, Some(r.get(b)))?.is_some() { return Ok(()); }
        let (start, stop, step) = slice_args(ctx, &r, c)?;
        let values = ctx.collect(&r.get(b))?;
        ctx.t_set_slice(&r.get(a), values, start, stop, step)
    }

    fn lumen_d1_get_super(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm).clone();
        let value = ctx.t_super(&r.get(b), &r.get(c), &name)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_super_at(ctx, r, a, b, c, imm) {
        let (receiver, home) = (b & 0xffff, b >> 16);
        if let Some(v) = r.peek(home, |home| ctx.t_inherited_for_site(c as usize - 1, home, ctx.constant(imm))) {
            r.set(a, v);
            return Ok(());
        }
        r.peek(home, |home| ctx.t_keep_read(None, &ctx.t_get_prototype(home), ctx.constant(imm)));
        let value = ctx.t_super(&r.get(receiver), &r.get(home), &ctx.constant(imm).clone())?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_get_private(ctx, r, a, b, c, imm) {
        let key = ctx.constant(imm & !abi::SHARED_MEMBER);
        let value = ctx.t_get_private(&r.get(b), &r.get(c), key, imm & abi::SHARED_MEMBER != 0)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_private(ctx, r, a, b, c, imm) {
        let key = ctx.constant(imm & !abi::SHARED_MEMBER);
        ctx.t_set_private(&r.get(b), &r.get(c), key, r.get(a), imm & abi::SHARED_MEMBER != 0)
    }

    fn lumen_d1_new(ctx, r, a, b, c, imm) {
        let (takes, inherits, imm) = (imm & abi::TAKES_ITEMS != 0, imm & abi::INHERITS != 0, imm & !(abi::TAKES_ITEMS | abi::INHERITS));
        let named = imm >> abi::LITERAL_SHIFT;
        let imm = if named != 0 { imm & ((1 << abi::LITERAL_SHIFT) - 1) } else { imm };
        let room = if c == 0 { b as usize } else { c as usize };
        let value = match imm {
            abi::LIST | abi::TUPLE if c == 0 => ctx.new_list_with(imm, room, core::iter::empty())?,
            abi::LIST | abi::TUPLE => ctx.new_list_of(imm, (0..c as usize).map(|i| if takes { r.take(b + i as u32) } else { r.get(b + i as u32) }))?,
            abi::VALUE if c == 0 => {
                let mut items = Vec::new();
                ctx.try_storage(|| items.try_reserve(room).ok())?;
                ctx.new_list(imm, items)?
            }
            abi::VALUE => ctx.new_list(imm, r.list(ctx, b, c)?)?,
            abi::SET => {
                let set = ctx.new_table(Table::new(abi::SET))?;
                for i in 0..c { ctx.raw_set(&set, r.get(b + i), Value::bool(true))?; }
                set
            }
            abi::OBJECT if inherits => {
                let proto = r.get(b - 1);
                ctx.can_be_inherited(&proto)?;
                let room = ctx.t_noted_room(&proto).max(if c == 0 { FIRST_ROOM } else { c as usize });
                let object = ctx.t_object_of(proto.read_table(Table::shape).flatten(), &proto, 0, room)?;
                for i in 0..c { ctx.raw_set(&object, r.get(b + 2 * i), r.get(b + 2 * i + 1))?; }
                object
            }
            abi::MAP | abi::OBJECT if c == 0 && room > 0 => {
                match ctx.t_root(imm) {
                    Some(root) => ctx.new_fielded(ctx.fielded_table(imm, root, room)?),
                    None => ctx.new_table(Table::new(imm))?,
                }
            }
            abi::MAP | abi::OBJECT | abi::CLASS => 'made: {
                if let Some(table) = ctx.t_new_shaped(imm, c as usize, &r, b)? {
                    break 'made table;
                }
                let table = ctx.new_table(Table::new(imm))?;
                if table.with_table(|t| t.reserve_entries(room)) != Some(true) { return ctx.exhausted(); }
                for i in 0..c { ctx.raw_set(&table, r.get(b + 2 * i), r.get(b + 2 * i + 1))?; }
                table
            }
            _ => return ctx.raise(abi::TYPE),
        };
        if named != 0 { ctx.t_keep_literal(named as usize - 1, &value, c as usize, inherits.then(|| r.get(b - 1)).as_ref()); }
        if takes && imm == abi::OBJECT { for i in 0..2 * c { drop(r.take(b + i)); } }
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_new_object(ctx, r, a, b, c, imm) {
        let proto = r.get(b);
        let value = if imm == abi::OBJECT {
            ctx.t_object_of(proto.read_table(Table::shape).flatten(), &proto, 0, FIRST_ROOM)?
        } else {
            let mut object = Table::new(imm);
            object.proto = proto;
            ctx.new_table(object)?
        };
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_use_layout(ctx, r, a, b, c, imm) {
        let shape = ctx.t_layout_shape(imm)?;
        let fixed = Fixed::bare(&shape);
        match r.peek(a, |class| class.with_table(|t| t.use_fixed(fixed))) {
            Some(()) => Ok(()),
            None => ctx.raise(abi::TYPE),
        }
    }

    fn lumen_d1_check(ctx, r, a, b, c, imm) {
        let fits = match b {
            abi::CHECK_TEXT => r.peek(a, |v| v.is_text()),
            abi::CHECK_OBJECT => ctx.constant(imm).read_table(|names| r.peek(a, |v| ctx.t_fits_layout(v, &names.items))) == Some(true),
            _ => false,
        };
        if fits { Ok(()) } else { ctx.raise(abi::TYPE) }
    }

    fn lumen_d1_get_slot(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm);
        if let Some(v) = r.peek(b, |on| on.read_table(|t| t.slot(c as usize, name))).flatten() {
            r.set(a, v);
            return Ok(());
        }
        let value = ctx.t_field(&r.get(b), name, false)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_set_slot(ctx, r, a, b, c, imm) {
        let name = ctx.constant(imm);
        let mut value = r.get(a);
        let slot = (c & !abi::SLOT_CONVERTS) as usize;
        if slot != c as usize {
            if let Some(to) = r.peek(b, |on| on.read_table(|t| t.declared_at(slot).cloned())).flatten() { value = ctx.t_to_declared(&to, value)?; }
        }
        if !(value.is_nil() && ctx.rules().has(Rules::NIL_REMOVES)) {
            if let Some(Ok(old)) = r.peek(b, |on| on.with_table(|t| t.set_slot(slot, name, value.clone()))) {
                drop(old);
                return Ok(());
            }
        }
        ctx.set_field(&r.get(b), name, value)
    }

    fn lumen_d1_runs_native(ctx, r, a, b, c, imm) {
        let (id, kinds) = (imm & abi::RUNS_ID, imm / (abi::RUNS_ID + 1));
        let word = r.word(b);
        let method = if c == 0 { 0 } else { abi::NATIVE_METHOD };
        let runs = word.tag == abi::NATIVE && word.bits == method | u64::from(id) && (c == 0 || Intrinsic::from_id(id).is_some_and(Intrinsic::calls_receiver) || {
            let on = r.get(c - 1);
            let plain = on.read_table(|t| (t.kind, t.proto.is_nil() && t.linear.is_empty() && (t.kind != abi::LIST || t.bare())));
            match plain {
                // The method of another kind of container.
                Some((kind, _)) if kinds & 1 << kind == 0 => false,
                // What it gives is stepped through without an iterator, and pairs may be taken apart without theirs.
                Some((abi::LIST, plain)) => {
                    let gives = [Intrinsic::ListKeys, Intrinsic::ListValues, Intrinsic::ListEntries].iter().any(|gives| *gives as u32 == id);
                    plain && (!gives || ctx.steps_plainly(&on))
                }
                // The loop iterates it, which the program can have changed for all of them.
                Some((abi::MAP | abi::SET, true)) => ctx.hook(&on, abi::Hook::Next).is_none() && ctx.steps_plainly(&on),
                _ => false,
            }
        });
        r.set(a, Value::bool(runs));
        Ok(())
    }

    fn lumen_d1_append(ctx, r, a, b, c, imm) {
        if c == 1 && imm == 0 {
            if let Some(done) = ctx.push_register(&r, a, b) { return done.map(drop); }
        }
        let mut values = r.list(ctx, b, c)?;
        if imm != 0 { take_pack(ctx, &mut values)?; }
        ctx.t_append(&r.get(a), values)
    }

    fn lumen_d1_extend(ctx, r, a, b, c, imm) {
        ctx.t_extend_reg(&r, a, b, c)
    }

    fn lumen_d1_get_prototype(ctx, r, a, b, c, imm) {
        r.set(a, ctx.t_get_prototype(&r.get(b)));
        Ok(())
    }

    fn lumen_d1_set_prototype(ctx, r, a, b, c, imm) {
        ctx.t_set_prototype(&r.get(a), r.get(b))
    }

    fn lumen_d1_new_class(ctx, r, a, b, c, imm) {
        let bases = r.list(ctx, b, c)?;
        let class = ctx.t_new_class(ctx.constant(imm).clone(), &bases)?;
        r.set(a, class);
        Ok(())
    }

    fn lumen_d1_accessor(ctx, r, a, b, c, imm) {
        ctx.t_accessor(&r.get(a), &r.get(b), r.get(c), imm & 1 != 0)?;
        if imm & abi::ACCESSOR_HIDDEN != 0 { ctx.t_hide(&r.get(a), &r.get(b), true)?; }
        Ok(())
    }

    fn lumen_d1_define(ctx, r, a, b, c, imm) {
        let (scratch, imm) = (imm >> 1, imm & 1);
        let mut value = r.get(c);
        if let (Some(site), true) = (requested_site(&r, scratch), imm != 0) {
            // A field that adds nothing but itself is one of a store, too, and what the place learns is the same.
            value = match r.peek(a, |on| r.peek(b, |key| ctx.t_add_step(on, key, value, Some(site)))) {
                Ok(()) => { r.set(scratch, Value::NIL); return Ok(()); }
                Err(v) => v,
            };
            value = match r.peek(a, |on| r.peek(b, |key| ctx.t_store_slot(on, key, value))) {
                Ok(found) => {
                    if let Some((name, _)) = r.peek(b, |key| ctx.name_hint(key)) { r.peek(a, |on| ctx.t_keep_slot(on, site, name, found)); }
                    fill_site(ctx, &r, scratch, Some(found));
                    return Ok(());
                }
                Err(v) => v,
            };
            r.set(scratch, Value::NIL);
            value = match ctx.t_add_known(&r.get(a), &r.get(b), value, Some(site)) {
                Ok(done) => return done,
                Err(v) => v,
            };
        }
        if imm != 0 {
            value = match r.peek(a, |on| r.peek(b, |key| ctx.t_define_step(on, key, value))) {
                Ok(()) => return Ok(()),
                Err(v) => v,
            };
        }
        ctx.t_define(&r.get(a), &r.get(b), value, imm != 0)
    }

    fn lumen_d1_instance_of(ctx, r, a, b, c, imm) {
        let yes = ctx.instance_of(&r.get(b), &r.get(c))?;
        r.set(a, Value::bool(yes));
        Ok(())
    }

    fn lumen_d1_copy_value(ctx, r, a, b, c, imm) {
        let value = ctx.t_copy_value(&r.get(b), 0)?;
        r.set(a, value);
        Ok(())
    }

    fn lumen_d1_new_filled(ctx, r, a, b, c, imm) {
        let count = ctx.to_int(&r.get(b))?;
        let element = ctx.constant(imm).clone();
        let list = ctx.t_filled(abi::LIST, count, &element)?;
        r.set(a, list);
        Ok(())
    }

    fn lumen_d1_new_repeated(ctx, r, a, b, c, imm) {
        let count = ctx.to_int(&r.get(b))?;
        let list = ctx.t_filled(imm, count, &r.get(c))?;
        r.set(a, list);
        Ok(())
    }

    fn lumen_d1_set_run(ctx, r, a, b, c, imm) {
        let mut values = r.list(ctx, b, c)?;
        if imm & abi::OPEN_PACK != 0 { take_pack(ctx, &mut values)?; }
        ctx.t_set_run(&r.get(a), i64::from(imm & !abi::OPEN_PACK), values)
    }

    fn lumen_d1_iterate(ctx, r, a, b, c, imm) {
        ctx.t_iterate_reg(&r, a, b, c, imm)
    }

    fn lumen_d1_next(ctx, r, a, b, c, imm) {
        match ctx.t_next_reg(&r, b, imm)? {
            Some(v) => {
                r.set(a, v);
                r.set(c, Value::bool(true));
            }
            None => {
                r.set(a, Value::NIL);
                r.set(c, Value::bool(false));
            }
        }
        Ok(())
    }

    fn lumen_d1_next_pair(ctx, r, a, b, c, imm) {
        ctx.t_next_pair_reg(&r, a, b, c, imm)
    }

    fn lumen_d1_for_in_prep(ctx, r, a, b, c, imm) {
        let generator = r.get(a);
        if ctx.t_is_iterator(&generator) { return Ok(()); }
        if generator.table_kind().is_some() {
            if let Some(h) = ctx.hook(&generator, Hook::Iterate) {
                let triple = ctx.call_values(&h, vec![generator])?;
                for i in 0..3 { r.set(a + i as u32, triple.get(i).cloned().unwrap_or(Value::NIL)); }
                return Ok(());
            }
        }
        if ctx.is_callable(&generator) { return Ok(()); }
        let iterator = ctx.iterate(&generator, 3)?;
        r.set(a, iterator);
        r.set(a + 1, Value::NIL);
        r.set(a + 2, Value::NIL);
        Ok(())
    }

    fn lumen_d1_for_in_next(ctx, r, a, b, c, imm) {
        let generator = r.get(a);
        let want = b.max(1);
        if ctx.t_is_iterator(&generator) {
            let (first, second) = match ctx.t_step_any(&generator)? {
                None => (Value::NIL, Value::NIL),
                Some(Yield::One(v)) if !super::super::library::strict_calls(ctx) || v.table_kind() != Some(abi::TUPLE) => (v, Value::NIL),
                Some(Yield::Pair(k, v)) => (k, v),
                Some(rest) => {
                    let values = match rest { Yield::One(v) => ctx.collect(&v)?, Yield::Many(vs) => vs, Yield::Pair(k, v) => vec![k, v] };
                    for i in 0..want { r.set(a + 3 + i, values.get(i as usize).cloned().unwrap_or(Value::NIL)); }
                    return Ok(());
                }
            };
            r.set(a + 3, first);
            if want > 1 { r.set(a + 4, second); }
            for i in 2..want { r.set(a + 3 + i, Value::NIL); }
            return Ok(());
        }
        if let Some(pair) = ctx.native_step(&generator, &r.get(a + 1), &r.get(a + 2))? {
            let (key, value) = pair.unwrap_or((Value::NIL, Value::NIL));
            if !key.is_nil() { r.set(a + 2, key.clone()); }
            r.set(a + 3, key);
            if want > 1 { r.set(a + 4, value); }
            for i in 2..want { r.set(a + 3 + i, Value::NIL); }
            return Ok(());
        }
        let values = ctx.call_values(&generator, vec![r.get(a + 1), r.get(a + 2)])?;
        if let Some(first) = values.first().filter(|v| !v.is_nil()) { r.set(a + 2, first.clone()); }
        for i in 0..want {
            r.set(a + 3 + i, values.get(i as usize).cloned().unwrap_or(Value::NIL));
        }
        Ok(())
    }

    fn lumen_d1_unpack(ctx, r, a, b, c, imm) {
        let count = c as usize;
        if imm < 2 && ctx.t_unpack_items(&r, a, b, count, imm == 1) { return Ok(()); }
        let most = match imm { 0 => count, 1 => count + 1, _ => usize::MAX };
        let (values, unfinished) = ctx.take(&r.get(b), most)?;
        let given = values.len();
        let at = |i: usize| values.get(i).cloned().unwrap_or(Value::NIL);
        match imm {
            0 => {
                if let Some(iterator) = &unfinished { ctx.t_close(iterator)?; }
                for i in 0..count { r.set(a + i as u32, at(i)); }
            }
            1 => {
                if given != count {
                    let (variant, second) = if given < count {
                        (abi::MSG_UNPACK_SHORT, alloc::format!("{given}"))
                    } else {
                        (abi::MSG_UNPACK_LONG, if unfinished.is_none() { alloc::format!(", got {given}") } else { alloc::string::String::new() })
                    };
                    let operands = vec![alloc::format!("{count}"), second];
                    return ctx.raise_with(abi::UNPACK_COUNT, variant, operands);
                }
                for i in 0..count { r.set(a + i as u32, at(i)); }
            }
            _ => {
                let star = imm as usize - 2;
                if star >= count { return ctx.raise(abi::MALFORMED); }
                let fixed = count - 1;
                if given < fixed {
                    let operands = vec![alloc::format!("at least {fixed}"), alloc::format!("{given}")];
                    return ctx.raise_with(abi::UNPACK_COUNT, abi::MSG_UNPACK_SHORT, operands);
                }
                let tail = fixed - star;
                let mut rest = Vec::new();
                ctx.try_storage(|| rest.try_reserve_exact(given - fixed).ok())?;
                rest.extend(values[star..given - tail].iter().cloned());
                for i in 0..star { r.set(a + i as u32, at(i)); }
                r.set(a + star as u32, ctx.new_list(abi::LIST, rest)?);
                for i in 0..tail { r.set(a + (star + 1 + i) as u32, at(given - tail + i)); }
            }
        }
        Ok(())
    }

    fn lumen_d1_close_iterator(ctx, r, a, b, c, imm) {
        let (result, called) = ctx.t_close_reg(&r, a)?;
        if imm == 1 {
            r.set(b, result);
            r.set(c, Value::bool(called));
        }
        Ok(())
    }
}

#[cfg(test)]
mod field_site_tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn read(ctx: &Context, on: &Value, request: Word) -> (Word, Word) {
        let mut regs = [Value::NIL, on.clone(), Value::plain(request)];
        // SAFETY: the module supplies name 1 and all three registers are live.
        let status = unsafe {
            lumen_d1_get_field(ctx as *const Context as *mut Context, regs.as_mut_ptr().cast(), 0, 1, 2 << 1, 1)
        };
        assert_eq!(status, crate::aot_abi::OK);
        (regs[0].word(), regs[2].word())
    }

    #[test]
    fn field_site_legacy_zero_and_mismatched_requests_return_uncached_results() {
        with_names(Rules::FIELDS_ARE_KEYS, &["first", "second"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(10)).unwrap();
            ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(20)).unwrap();
            let shape = on.read_table(|t| t.shape_at(1)).flatten().unwrap();
            let legacy = Word { tag: abi::NIL, aux: 1, bits: shape };
            let wrong_id = Word { aux: 3, ..Word::field_site(2) };
            for request in [Word::NIL, legacy, Word::field_site(0), wrong_id] {
                assert_eq!(read(ctx, &on, request), (Word::int(20), Word::NIL));
            }
            let mut regs = [Value::int(42), on.clone(), Value::plain(legacy)];
            // SAFETY: the unmarked store names the same field and live scratch
            // register. The read without scratch must leave its result intact.
            unsafe {
                let raw = ctx as *const Context as *mut Context;
                let base = regs.as_mut_ptr().cast();
                assert_eq!(lumen_d1_set_field(raw, base, 0, 1, 2, 1), crate::aot_abi::OK);
                assert_eq!(lumen_d1_get_field(raw, base, 0, 1, 0, 1), crate::aot_abi::OK);
            }
            assert_eq!(regs[0].word(), Word::int(42));
            assert_eq!(regs[2].word(), Word::NIL);
            assert_eq!(read(ctx, &on, Word::NIL), (Word::int(42), Word::NIL));
            assert!(ctx.state().methods.borrow().is_empty());
        });
    }

    #[test]
    fn field_site_new_context_learns_its_own_layout_and_storage() {
        // Close each context before opening the next. Address reuse must be
        // harmless even if the second layout is shorter than the first.
        for first in [true, false] {
            with_names(Rules::FIELDS_ARE_KEYS, &["first", "second"], |ctx| {
                let stack = ctx.state().activations.header();
                // SAFETY: the current thread owns the open, idle context.
                assert_eq!(unsafe { (*stack).method_count }, 0);
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                if first { ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(10)).unwrap(); }
                ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(20)).unwrap();
                let index = usize::from(first);
                let shape = on.read_table(|t| t.shape_at(index)).flatten().unwrap();
                let owners = on.payload().unwrap().strong();
                assert_eq!(read(ctx, &on, Word::field_site(2)), (Word::int(20), Word::NIL));
                let mut regs = [Value::int(30), on.clone(), Value::plain(Word::field_site(3))];
                // SAFETY: register 2 is the scratch word and constant 1 names the existing field.
                let status = unsafe {
                    lumen_d1_set_field(ctx as *const Context as *mut Context, regs.as_mut_ptr().cast(), 0, 1, 2, 1)
                };
                assert_eq!(status, crate::aot_abi::OK);
                assert_eq!(regs[2].word(), Word::NIL);
                drop(regs);
                assert_eq!(read(ctx, &on, Word::field_site(2)), (Word::int(30), Word::NIL));
                assert_eq!(on.payload().unwrap().strong(), owners);
                let sites = ctx.state().methods.borrow();
                assert_eq!(sites[0].slot, 0);
                for s in &sites[1..3] {
                    assert_eq!((s.shape, s.slot), (shape, index as u32 + 1));
                    assert!(s.function.is_nil() && s.proto.is_nil());
                }
            });
        }
    }

    #[test]
    fn field_site_accessor_replaces_a_fixed_slot_without_changing_shape() {
        for layout in [true, false] {
            with_names(Rules::FIELDS_ARE_KEYS, &["field"], |ctx| {
                let key = ctx.constant(0);
                let layout_shape = Rc::new(Shape::layout(vec![key.clone()].into_boxed_slice(), true));
                ctx.state().layouts.borrow_mut().push(Some(layout_shape.clone()));
                let mut table = Table::new(abi::OBJECT);
                table.use_fixed(ctx.t_born_slots(layout_shape).unwrap());
                let on = ctx.new_table(table).unwrap();
                let shape = on.read_table(|t| t.shape_at(0)).flatten().unwrap();
                let write = |n| {
                    let mut regs = [Value::int(n), on.clone(), Value::plain(Word::field_site(1))];
                    let raw = ctx as *const Context as *mut Context;
                    // SAFETY: name 0, fixed slot 0 and scratch register 2 are valid.
                    unsafe {
                        let base = regs.as_mut_ptr().cast();
                        if layout { lumen_d1_set_slot(raw, base, 0, 1, 0, 0) }
                        else { lumen_d1_set_field(raw, base, 0, 1, 2, 0) }
                    }
                };
                assert_eq!(write(1), crate::aot_abi::OK);
                if !layout { assert_eq!(ctx.state().methods.borrow()[0].slot, 1); }
                let hash = ctx.hash(key).unwrap();
                let pair = Getset { get: Value::NIL, set: Value::NIL, configurable: true };
                on.with_table(|t| t.put(hash, key, Prop::Getset(alloc::boxed::Box::new(pair)), |k| k.same(key)));
                assert_eq!(on.read_table(|t| t.direct.shape), Some(shape));
                assert_eq!(write(2), crate::aot_abi::EXCEPTION);
                assert!(on.read_table(|t| t.slot(0, key)).flatten().is_none());
                if !layout { assert_eq!(ctx.state().methods.borrow()[0].slot, 0); }
            });
        }
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_store_that_adds_its_field_tells_the_site_the_step() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["first", "second"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let on = ctx.new_object_with(abi::OBJECT, &proto).unwrap();
            let mut regs = [Value::int(4), on.clone(), Value::NIL];
            for name in [0, 1] {
                regs[2] = Value::plain(Word::field_site(name + 1));
                let raw = ctx as *const Context as *mut Context;
                // SAFETY: registers 0 to 2 and both names are valid.
                assert_eq!(unsafe { lumen_d1_set_field(raw, regs.as_mut_ptr().cast(), 0, 1, 2, name) }, crate::aot_abi::OK);
                assert!(regs[2].is_nil());
            }
            let last = on.read_table(|t| t.shape_at(1)).flatten().unwrap();
            let sites = ctx.state().methods.borrow();
            assert_eq!((sites[1].slot, sites[1].function.tag(), sites[1].function.word().aux), (0, abi::NIL, 2));
            assert_eq!((sites[1].function.word().bits, sites[1].key), (last, table::proto_key(&proto)));
            assert_eq!(sites[1].shape, sites[0].function.word().bits);
            // Room is offered only while nothing has to hear of a new field.
            let room = |v: &Value| v.read_table(|t| (t.direct.grown != 0, t.direct.field_room >= 2)).unwrap();
            assert_eq!(room(&on), (true, true));
            for flag in [CLOSED, READONLY, SEALED, WATCHED] {
                on.with_table(|t| t.flags |= flag).unwrap();
                assert_eq!(room(&on), (false, false));
                on.with_table(|t| t.flags &= !flag).unwrap();
            }
            assert_eq!(room(&on), (true, true));
        });
    }

    #[test]
    fn an_object_in_the_slot_of_a_dead_one_has_nothing_of_it() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["first", "second"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = child.payload().unwrap().strong();
            let mut pair = [ctx.constant(0).clone(), child.clone()];
            // SAFETY: the registers are one complete pair.
            let regs = unsafe { Regs::new(pair.as_mut_ptr().cast()) };
            let make = |kind| ctx.t_new_shaped(kind, 1, &regs, 0).unwrap().unwrap();
            let old = make(abi::OBJECT);
            old.with_table(|t| { t.proto = child.clone(); t.flags = CLOSED; t.labels = (3, 4); }).unwrap();
            old.read_table(|t| t.note_lack(5)).unwrap();
            drop(old);
            assert_eq!(child.payload().unwrap().strong(), owners + 1);
            let new = make(abi::MAP);
            new.read_table(|t| {
                assert_eq!((t.kind, t.flags, t.labels, t.lacks()), (abi::MAP, 0, (0, 0), 0));
                assert!(t.proto.is_nil());
                assert_eq!(t.entries(), 1);
            }).unwrap();
            assert!(ctx.raw_get(&new, ctx.constant(0)).unwrap().unwrap().same(&child));
            assert!(ctx.raw_get(&new, ctx.constant(1)).unwrap().is_none());
            // A table that holds more than fields goes away as a whole.
            new.with_table(|t| t.items.push(Value::int(1))).unwrap();
            drop(new);
            assert_eq!(child.payload().unwrap().strong(), owners + 1);
        });
    }

    #[test]
    fn a_store_keeps_to_what_the_field_of_a_layout_declares() {
        with_names(Rules::FIELDS_ARE_KEYS, &["count", "label", "next", "any"], |ctx| {
            let name = |i: u32| ctx.constant(i).clone();
            let names: Vec<Value> = (0..4).map(name).collect();
            let kinds = vec![Declared::Tag(abi::INT), Declared::Text, Declared::Object(names[..3].into()), Declared::Any];
            let shape = Rc::new(Shape::layout(names.clone().into_boxed_slice(), true).declaring(kinds.into_boxed_slice()));
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            on.with_table(|t| t.use_fixed(ctx.t_born_slots(shape).unwrap()));
            let other = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let field = |i: usize| ctx.t_field_opt(&on, &names[i]).unwrap().unwrap();
            // Twice, so that the second store meets what the first one left in the caches.
            for n in [7.9, 8.2] {
                ctx.set_field(&on, &names[0], Value::num(n)).unwrap();
                assert_eq!(field(0).word(), Word::int(n as i64));
                ctx.set(&on, names[0].clone(), Value::bool(true)).unwrap();
                assert_eq!(field(0).word(), Word::int(1));
                ctx.set_field(&on, &names[1], names[2].clone()).unwrap();
                assert!(ctx.set_field(&on, &names[1], Value::int(1)).is_err());
                assert!(field(1).same(&names[2]));
                ctx.set_field(&on, &names[2], on.clone()).unwrap();
                assert!(ctx.set_field(&on, &names[2], other.clone()).is_err());
                assert!(field(2).same(&on));
                ctx.set_field(&on, &names[2], Value::NIL).unwrap();
                assert!(field(2).is_nil());
                ctx.set_field(&on, &names[3], Value::num(n)).unwrap();
                assert_eq!(field(3).as_num(), Some(n));
            }
        });
    }

    #[test]
    fn field_site_keeps_two_layouts_without_retaining_owners() {
        with_names(Rules::FIELDS_ARE_KEYS, &["first", "second"], |ctx| {
            let a = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let b = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&a, ctx.constant(1).clone(), Value::int(2)).unwrap();
            ctx.raw_set(&b, ctx.constant(0).clone(), Value::int(3)).unwrap();
            ctx.raw_set(&b, ctx.constant(1).clone(), Value::int(4)).unwrap();
            let (left, right) = (a.read_table(|t| t.shape_at(0)).flatten().unwrap(), b.read_table(|t| t.shape_at(1)).flatten().unwrap());
            let counts = || (a.payload().unwrap().strong(), b.payload().unwrap().strong());
            let initial = counts();
            let which = || {
                let sites = ctx.state().methods.borrow();
                let s = &sites[0];
                assert!(s.function.is_nil() && s.proto.is_nil());
                (s.shape, s.slot, s.key, s.passes)
            };
            let site = Word::field_site(1);
            assert_eq!(read(ctx, &a, site), (Word::int(2), Word::NIL));
            assert_eq!(which(), (left, 1, 0, 0));
            for _ in 0..2 {
                assert_eq!(read(ctx, &b, site), (Word::int(4), Word::NIL));
                assert_eq!(which(), (right, 2, left, 2));
            }
            assert_eq!(read(ctx, &a, site), (Word::int(2), Word::NIL));
            assert_eq!(which(), (left, 1, right, 3));
            assert_eq!(initial, counts());
            let mut words = [Value::NIL, Value::plain(site)];
            // SAFETY: the two local words outlive this single use of Regs.
            let r = unsafe { Regs::new(words.as_mut_ptr().cast()) };
            fill_site(ctx, &r, 1, None);
            assert_eq!(which(), (0, 0, 0, 0));
        });
    }

    #[test]
    fn a_shape_shares_slot_numbers_across_objects_but_never_their_values() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["first", "field"], |ctx| {
            let make = |n| {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(0)).unwrap();
                ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(n)).unwrap();
                on
            };
            let (a, b) = (make(7), make(8));
            let (at, key) = abi::ShapeSlots::key(1, ctx.state().activations.rule_set()).unwrap();
            let slot = |on: &Value| on.read_table(|t| t.fixed.as_ref().unwrap().shape.slots.0[at].get()).unwrap();
            assert_eq!(slot(&b), 0);
            assert_eq!(read(ctx, &a, Word::field_site(1)).0, Word::int(7));
            assert_eq!(slot(&b), key | 1);
            assert_eq!(read(ctx, &b, Word::field_site(2)).0, Word::int(8));
            ctx.remove(&b, ctx.constant(1)).unwrap();
            assert_eq!(slot(&b), 0);
            assert_eq!(slot(&a), key | 1);
        });
    }

    #[test]
    fn a_place_with_many_shapes_finds_the_slots_by_shape_and_name() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "wanted", "b", "c", "d", "e"], |ctx| {
            for before in 0..5u32 {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                for name in (0..=before).filter(|&n| n != 1) { ctx.raw_set(&on, ctx.constant(name).clone(), Value::int(0)).unwrap(); }
                ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(i64::from(before) + 10)).unwrap();
                let wanted = Word::int(i64::from(before) + 10);
                let kept = |name| ctx.t_looked_up(&on, name).map(|found| match found { Found::Plain(v) => v.word(), _ => panic!("a plain field") });
                assert_eq!(kept(1), None);
                assert_eq!(read(ctx, &on, Word::field_site(1)).0, wanted);
                // The first shape needs nothing but the record of the place.
                if before < 2 { continue; }
                assert_eq!(kept(1), Some(wanted));
                assert_eq!(kept(0), None);
                // The slot is kept, not what is in it.
                ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(99)).unwrap();
                assert_eq!(kept(1), Some(Word::int(99)));
                assert_eq!(read(ctx, &on, Word::field_site(1)), (Word::int(99), Word::NIL));
                ctx.remove(&on, ctx.constant(1)).unwrap();
                assert_eq!(kept(1), None);
            }
        });
    }

    #[test]
    fn an_inherited_value_is_kept_until_a_table_it_came_through_changes() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["own", "inherited"], |ctx| {
            let (own, inherited) = (ctx.constant(0), ctx.constant(1));
            let make = |proto: &Value| {
                let on = ctx.new_object_with(abi::OBJECT, proto).unwrap();
                ctx.raw_set(&on, own.clone(), Value::int(1)).unwrap();
                on
            };
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&proto, inherited.clone(), Value::int(7)).unwrap();
            let on = make(&proto);
            // The count of changes is one for the process: another test can move it in between.
            let hit = (0..200).any(|_| {
                assert_eq!(read(ctx, &on, Word::field_site(1)).0, Word::int(7));
                matches!(ctx.t_looked_up(&on, 1), Some(Found::Plain(v)) if v.word() == Word::int(7))
            });
            assert!(hit);
            // The same shape with another prototype, and no prototype.
            let empty = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert!(ctx.t_looked_up(&make(&empty), 1).is_none());
            assert!(ctx.t_looked_up(&make(&Value::NIL), 1).is_none());
            ctx.raw_set(&proto, inherited.clone(), Value::int(8)).unwrap();
            assert!(ctx.t_looked_up(&on, 1).is_none());
            assert_eq!(read(ctx, &on, Word::field_site(1)).0, Word::int(8));
            ctx.raw_set(&on, inherited.clone(), Value::int(9)).unwrap();
            assert!(ctx.t_looked_up(&on, 1).is_none());
            assert_eq!(read(ctx, &on, Word::field_site(1)).0, Word::int(9));
        });
    }

    #[test]
    fn only_a_name_that_was_asked_for_counts_as_a_change() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["own", "inherited", "other"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for n in [1, 2] { ctx.raw_set(&proto, ctx.constant(n).clone(), Value::int(7)).unwrap(); }
            let on = ctx.new_object_with(abi::OBJECT, &proto).unwrap();
            ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(1)).unwrap();
            // The count of changes is one for the process: another test can move it in between.
            let stays = |name: u32| (0..200).any(|k| {
                assert_eq!(read(ctx, &on, Word::field_site(1)).0.tag, abi::INT);
                let before = changes();
                ctx.raw_set(&proto, ctx.constant(name).clone(), Value::int(k)).unwrap();
                changes() == before
            });
            assert!(stays(2));
            assert!(!stays(1));
            assert!(proto.change_table(|t| Some(t.watch(Some(&[ctx.hash(ctx.constant(2)).unwrap()])))).is_some());
            assert!(!stays(2));
            // What removes or adds more than one name counts, whoever asked for what.
            let before = changes();
            proto.with_table(|_| {}).unwrap();
            assert_ne!(changes(), before);
        });
    }

    #[test]
    fn a_copy_of_a_record_has_its_fields_in_the_object_and_what_is_defined_after_it() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["x", "y", "hand"], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            let from = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for n in 0..2 { ctx.raw_set(&from, ctx.constant(n).clone(), item.clone()).unwrap(); }
            let to = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert!(ctx.t_spread_slots(&to, &from));
            assert_eq!(owners(), before + 4);
            let shape = |v: &Value| (v.payload().unwrap().borrow().shape, v.read_table(|t| t.direct.shape).unwrap());
            assert_eq!(shape(&to), shape(&from));
            assert_ne!(shape(&to).0, 0);
            {
                let lookups = ctx.state().lookups.borrow();
                let kept = lookups.find(shape(&from).1, ctx.t_lookup_key(0) | abi::Lookup::COPIES).unwrap();
                assert_eq!((kept.kind, kept.value.word().aux), (abi::LOOKUP_COPY, 2));
            }
            // It is empty no more, and nothing is copied into itself.
            assert!(!ctx.t_spread_slots(&to, &from) && !ctx.t_spread_slots(&to, &to));
            // A definition that has a site adds the field, and then replaces it.
            for n in [16, 17] {
                let mut words = [to.clone(), ctx.constant(2).clone(), Value::int(n), Value::plain(Word::field_site(1))];
                // SAFETY: the words outlive the call, and register 3 is the scratch register with the site.
                let status = unsafe {
                    lumen_d1_define(ctx as *const Context as *mut Context, words.as_mut_ptr().cast(), 0, 1, 2, 1 | 3 << 1)
                };
                assert_eq!((status, words[3].word()), (crate::aot_abi::OK, Word::NIL));
                assert_eq!(ctx.field(&to, ctx.constant(2)).unwrap().as_index(), Some(n));
                assert_eq!(to.read_table(Table::count), Some(3));
            }
            assert!(ctx.lookup(&from, ctx.constant(2)).unwrap().is_none());
            drop((from, to));
            assert_eq!(owners(), before);
        });
    }

    #[test]
    fn only_an_own_getter_is_taken_for_one() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["first", "second"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let (first, second) = (ctx.constant(0), ctx.constant(1));
            ctx.raw_set(&on, first.clone(), Value::int(1)).unwrap();
            let hash = ctx.hash(second).unwrap();
            for get in [Value::int(3), Value::NIL] {
                let pair = Getset { get: get.clone(), set: Value::NIL, configurable: true };
                on.with_table(|t| t.put(hash, second, Prop::Getset(alloc::boxed::Box::new(pair)), |k| k.same(second)));
                assert_eq!(ctx.t_own_getter(&on, second).map(|v| v.word()), (!get.is_nil()).then(|| get.word()));
                assert!(ctx.t_own_getter(&on, first).is_none());
            }
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn a_getter_of_a_watched_object_without_a_shape_is_kept_for_that_object() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["hidden", "read"], |ctx| {
            let (hidden, read) = (ctx.constant(0), ctx.constant(1));
            let hash = ctx.hash(read).unwrap();
            let make = |get: i64| {
                let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.t_define(&on, hidden, Value::int(1), false).unwrap();
                ctx.t_store_accessors(&on, read, Some(Value::int(get)), None, None).unwrap();
                on
            };
            let (on, other) = (make(3), make(4));
            let known = |on: &Value| match ctx.t_looked_up(on, 1) {
                Some(super::super::known::Found::Getter(get)) => get.as_index(),
                _ => None,
            };
            let ask = |on: &Value| { ctx.t_keep_read(None, on, read); known(on) };
            // Nobody inherits from it.
            assert_eq!(ask(&on), None);
            super::super::access::watch_table(&on, Some(&[hash]));
            assert_eq!([ask(&on), known(&other)], [Some(3), None]);
            ctx.t_store_accessors(&on, read, Some(Value::int(5)), None, None).unwrap();
            assert_eq!([known(&on), ask(&on)], [None, Some(5)]);
            ctx.t_set_prototype(&on, other.clone()).unwrap();
            assert_eq!([known(&on), ask(&on)], [None, Some(5)]);
        });
    }

    #[test]
    fn a_store_for_a_receiver_calls_the_setters_of_the_parent_and_else_defines_a_field() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["plain", "fixed", "late"], |ctx| {
            let [plain, fixed, late] = [0, 1, 2].map(|i| ctx.constant(i));
            let make = |proto: &Value| ctx.new_object_with(abi::OBJECT, proto).unwrap();
            let parent = make(&Value::NIL);
            ctx.raw_set(&parent, plain.clone(), Value::int(1)).unwrap();
            ctx.t_store_accessors(&parent, fixed, Some(Value::int(3)), Some(Value::NIL), None).unwrap();
            let on = make(&parent);
            let own = |on: &Value, name: &Value| ctx.raw_get(on, name).unwrap().and_then(|v| v.as_index());
            for (at, from) in [&parent, &Value::NIL].into_iter().enumerate() {
                for name in [plain, late] {
                    assert_eq!(ctx.t_set_for(from, name, Value::int(7 + at as i64), &on), Ok(true));
                    assert_eq!(own(&on, name), Some(7 + at as i64));
                }
            }
            assert_eq!([own(&parent, plain), own(&parent, late)], [Some(1), None]);
            assert_eq!(ctx.t_set_for(&parent, fixed, Value::int(7), &on), Ok(false));
            let closed = make(&parent);
            closed.with_table(|t| t.flags |= CLOSED);
            assert_eq!([plain, late].map(|name| ctx.t_set_for(&parent, name, Value::int(7), &closed)), [Ok(false); 2]);
            assert_eq!(ctx.t_set_for(&parent, late, Value::int(7), &Value::int(1)), Ok(false));
        });
    }

    #[test]
    fn a_method_of_the_parent_is_kept_for_what_inherits_from_it() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["run"], |ctx| {
            let run = ctx.constant(0);
            let make = |proto: &Value| ctx.new_object_with(abi::OBJECT, proto).unwrap();
            let above = make(&Value::NIL);
            ctx.raw_set(&above, run.clone(), Value::int(3)).unwrap();
            let parent = make(&above);
            let home = make(&parent);
            ctx.raw_set(&home, run.clone(), Value::int(9)).unwrap();
            let read = || ctx.t_inherited_for_site(1, &home, run).and_then(|v| v.as_index());
            let holds = || ctx.state().methods.borrow().get(1).is_some_and(|s| s.key == table::proto_key(&parent) && s.changes == table::changes());
            assert_eq!((read(), holds()), (Some(3), true));
            ctx.raw_set(&parent, run.clone(), Value::int(4)).unwrap();
            assert!(!holds());
            assert_eq!((read(), holds()), (Some(4), true));
            ctx.t_set_prototype(&home, Value::NULL).unwrap();
            assert!(read().is_none());
        });
    }

    #[test]
    fn an_inherited_setter_is_kept_while_nothing_it_came_through_changes() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["own", "stored"], |ctx| {
            let (own, stored) = (ctx.constant(0), ctx.constant(1));
            let make = |proto: &Value| {
                let on = ctx.new_object_with(abi::OBJECT, proto).unwrap();
                ctx.raw_set(&on, own.clone(), Value::int(1)).unwrap();
                on
            };
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let pair = Getset { get: Value::NIL, set: Value::int(3), configurable: true };
            let hash = ctx.hash(stored).unwrap();
            proto.with_table(|t| t.put(hash, stored, Prop::Getset(alloc::boxed::Box::new(pair)), |k| k.same(stored)));
            let on = make(&proto);
            let known = |on: &Value| ctx.t_known_setter(on, 1).map(|v| v.word());
            assert_eq!(known(&on), None);
            // The count of changes is one for the process: another test can move it in between.
            let hit = (0..50).any(|_| { ctx.t_keep_setter(0, &on, 1); known(&on) == Some(Word::int(3)) });
            assert!(hit);
            // A read of the field is another question.
            assert!(ctx.t_looked_up(&on, 1).is_none());
            assert_eq!(known(&make(&Value::NIL)), None);
            on.with_table(|t| t.flags |= READONLY).unwrap();
            assert_eq!(known(&on), None);
            let on = make(&proto);
            ctx.raw_set(&proto, stored.clone(), Value::int(8)).unwrap();
            assert_eq!(known(&on), None);
            ctx.t_keep_setter(0, &on, 1);
            assert_eq!(known(&on), None);
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn steps_that_a_site_has_no_place_for_are_kept_by_shape_and_name() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["first", "second", "added"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            // Records without a prototype of their own take steps, too.
            let step = |field: u32, proto: &Value| {
                let on = ctx.new_object_with(abi::OBJECT, proto).unwrap();
                ctx.raw_set(&on, ctx.constant(field).clone(), Value::int(1)).unwrap();
                let shape = on.read_table(|t| t.direct.shape).unwrap();
                assert!(matches!(ctx.t_add_known(&on, ctx.constant(2), Value::int(5), Some(0)), Ok(Ok(()))));
                let after = on.read_table(|t| t.direct.shape).unwrap();
                let lookups = ctx.state().lookups.borrow();
                let kept = lookups.find(shape, ctx.t_lookup_key(2) | abi::Lookup::STORES);
                kept.is_some_and(|e| (e.kind, e.value.word().aux, e.value.word().bits) == (abi::LOOKUP_ADD, 2, after))
            };
            // The count of changes is one for the process, and the site takes another step now and then.
            for proto in [&proto, &Value::NIL] { assert!((0..50).any(|_| { step(0, proto); step(1, proto) })); }
            // Which is no setter.
            let on = ctx.new_object_with(abi::OBJECT, &proto).unwrap();
            ctx.raw_set(&on, ctx.constant(1).clone(), Value::int(1)).unwrap();
            assert!(ctx.t_known_setter(&on, 2).is_none());
        });
    }

    #[test]
    fn a_register_append_retries_outside_borrows_and_can_push_its_receiver() {
        with_names(Rules::default(), &[], |ctx| {
            let mut words = [ctx.new_list(abi::LIST, vec![Value::int(4)]).unwrap()];
            let base = words.as_mut_ptr().cast();
            // SAFETY: the register stays live across every edit.
            let r = unsafe { Regs::new(base) };
            let raw = core::ptr::from_ref(ctx).cast_mut();
            let cycle = ctx.new_list(abi::LIST, Vec::new()).unwrap();
            cycle.with_table(|t| t.items.push(cycle.clone()));
            let live = ctx.heap.live_objects();
            drop(cycle);
            let rejected = ctx.edit_list::<()>(&r, 0, usize::MAX, |_| panic!("edit without room"));
            assert!(matches!(rejected, Some(Err(crate::aot_abi::RESOURCE))));
            assert_eq!(ctx.pending.take(), crate::aot_abi::ALLOCATION);
            assert_eq!(ctx.heap.live_objects(), live - 1);
            assert_eq!(r.get(0).read_table(|t| t.items.len()), Some(1));
            for n in 2..=10 {
                // SAFETY: both operands name the same live register.
                assert_eq!(unsafe { lumen_d1_append(raw, base, 0, 0, 1, 0) }, crate::aot_abi::OK);
                assert_eq!(ctx.poll(), crate::aot_abi::OK);
                let list = r.get(0);
                assert_eq!((list.exposed_bounds(), list.read_table(|t| t.items[n - 1].same(&list))), (Some((n as u32, n as u32, true)), Some(true)));
            }
            r.set(0, Value::NIL);
            assert_eq!(ctx.poll(), crate::aot_abi::OK);
            assert_eq!(ctx.heap.live_objects(), live - 2);
        });
    }

    #[test]
    fn a_list_takes_the_items_that_nothing_reads_any_more() {
        with_names(Rules::default(), &[], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            for (flag, more) in [(0, 2), (abi::TAKES_ITEMS, 1)] {
                let mut words = [Value::NIL, item.clone(), Value::int(4)];
                let raw = core::ptr::from_ref(ctx).cast_mut();
                // SAFETY: the context and the three registers live across the call.
                assert_eq!(unsafe { lumen_d1_new(raw, words.as_mut_ptr().cast(), 0, 1, 2, abi::LIST | flag) }, crate::aot_abi::OK);
                assert_eq!(owners(), before + more);
                assert_eq!(words[1].is_nil() && words[2].is_nil(), flag != 0);
                assert!(words[0].read_table(|t| t.items.len() == 2 && t.items[0].same(&item)).unwrap());
                drop(words);
                assert_eq!(owners(), before);
            }
        });
    }

    #[test]
    fn an_object_takes_the_values_that_nothing_reads_any_more() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["x", "y"], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for (flags, more) in [(0, 2), (abi::TAKES_ITEMS, 1), (abi::INHERITS, 2), (abi::TAKES_ITEMS | abi::INHERITS, 1)] {
                let mut words = [Value::NIL, proto.clone(), ctx.constant(0).clone(), item.clone(), ctx.constant(1).clone(), Value::int(4)];
                let raw = core::ptr::from_ref(ctx).cast_mut();
                // SAFETY: the context and the registers live across the call.
                assert_eq!(unsafe { lumen_d1_new(raw, words.as_mut_ptr().cast(), 0, 2, 2, abi::OBJECT | flags) }, crate::aot_abi::OK);
                assert_eq!(owners(), before + more);
                assert_eq!(words[2..].iter().all(Value::is_nil), flags & abi::TAKES_ITEMS != 0);
                // The prototype is no item.
                assert!(words[1].same(&proto));
                assert!(ctx.t_field(&words[0], ctx.constant(0), false).unwrap().same(&item));
                assert_eq!(ctx.t_field(&words[0], ctx.constant(1), false).unwrap().as_index(), Some(4));
                drop(words);
                assert_eq!(owners(), before);
            }
        });
    }

    #[test]
    fn a_store_replaces_a_slot_only_where_compiled_code_may() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["first", "second"], |ctx| {
            let (first, second) = (ctx.constant(0), ctx.constant(1));
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || child.payload().unwrap().strong();
            let before = owners();
            ctx.raw_set(&on, first.clone(), Value::int(1)).unwrap();
            assert!(ctx.t_store_slot(&on, second, Value::int(2)).is_err());
            let shape = on.read_table(|t| t.shape_at(0)).flatten().unwrap();
            assert_eq!(ctx.t_store_slot(&on, first, child.clone()).ok(), Some((shape, 0)));
            assert_eq!(owners(), before + 1);
            assert!(ctx.get(&on, first).unwrap().same(&child));
            for flag in [CLOSED, READONLY, WATCHED] {
                on.with_table(|t| t.flags |= flag).unwrap();
                assert!(ctx.t_store_slot(&on, first, Value::int(3)).is_err());
                on.with_table(|t| t.flags &= !flag).unwrap();
            }
            assert!(ctx.t_store_slot(&on, first, Value::HOLE).is_err());
            assert!(ctx.t_store_slot(&on, first, Value::int(4)).is_ok());
            assert_eq!(owners(), before);
        });
    }

    #[test]
    fn field_site_reuses_only_distinct_own_slots_and_evicts_the_oldest() {
        with_names(Rules::FIELDS_ARE_KEYS, &[], |ctx| {
            let mut words = [Value::NIL, Value::NIL];
            // SAFETY: the two words stay live for the complete test.
            let r = unsafe { Regs::new(words.as_mut_ptr().cast()) };
            let add = |layout: Option<(u64, u32)>| {
                r.set(1, Value::plain(Word::field_site(1)));
                fill_site(ctx, &r, 1, layout);
                let sites = ctx.state().methods.borrow();
                let s = &sites[0];
                assert!(s.function.is_nil() && s.proto.is_nil());
                assert_eq!(s.changes == abi::MULTI_SLOT, s.function.word().bits != 0);
                [(s.shape, s.slot), (s.key, s.passes.saturating_sub(1)),
                 (s.function.word().bits, s.function.word().aux), (s.proto.word().bits, s.proto.word().aux)]
            };
            for i in 1..=4 { add(Some((2 * u64::from(i), i))); }
            assert_eq!(add(Some((8, 4))), [(8, 5), (6, 4), (4, 3), (2, 2)]);
            assert_eq!(add(Some((4, 2))), [(4, 3), (8, 5), (6, 4), (2, 2)]);
            assert_eq!(add(Some((12, 0))), [(12, 1), (4, 3), (8, 5), (6, 4)]);
            assert_eq!(add(None), [(0, 0); 4]);
            assert_eq!(add(Some((2, 6))), [(2, 7), (0, 0), (0, 0), (0, 0)]);
        });
    }

    #[test]
    fn field_site_length_and_absence_never_become_plain_slots() {
        with_names(Rules::FIELDS_ARE_KEYS, &[], |ctx| {
            let mut words = [Value::NIL, Value::NIL];
            // SAFETY: both words remain live and only this view uses them.
            let r = unsafe { Regs::new(words.as_mut_ptr().cast()) };
            let fill = |result| {
                r.set(1, Value::plain(Word::field_site(1)));
                fill_site(ctx, &r, 1, result);
                assert_eq!(r.word(1), Word::NIL);
            };
            for miss in [None, Some((0, 0)), Some((3, 0)), Some((8, abi::LENGTH_SLOT))] { fill(miss); }
            assert!(ctx.state().methods.borrow().is_empty());
            fill(Some((3, abi::LENGTH_SLOT)));
            assert_eq!(ctx.state().methods.borrow()[0].slot, abi::LENGTH_SLOT);
            fill(None);
            let sites = ctx.state().methods.borrow();
            assert_eq!((sites[0].shape, sites[0].slot), (0, 0));
        });
    }
}
